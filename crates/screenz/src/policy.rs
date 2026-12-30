//! Policy reader and process cache for the GUI binary.
//!
//! - Drawing, tray menus, widget animations, and capture paths read [`cached`] with zero registry I/O.
//! - Gated actions (share upload, update check/download/apply, History retention pass, Settings open/actions)
//!   call [`current`] or [`refresh`], which reads the registry fresh, updates the cache, and notifies the
//!   resident window if the effective policy changed.
//! - In tests, policy overrides, cache, and fresh-read counters are thread-local (and propagated explicitly
//!   into spawned worker threads via [`PolicyInherit`]), so parallel tests (`--test-threads=2`) never observe
//!   each other's policy state.

pub use screenz_core::policy::*;

#[cfg(not(test))]
mod imp {
    use super::*;
    use std::sync::{
        RwLock,
        atomic::{AtomicIsize, Ordering},
    };
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::PostMessageW,
    };

    static CACHE: RwLock<Option<Policy>> = RwLock::new(None);
    static NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);

    pub fn set_notify_hwnd(hwnd: HWND) {
        NOTIFY_HWND.store(hwnd.0 as isize, Ordering::Release);
    }

    pub fn cached() -> Policy {
        CACHE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default()
    }

    pub fn refresh() -> (Policy, bool) {
        let fresh = screenz_win::policy::read_policy();
        let changed = {
            let mut slot = CACHE.write().unwrap_or_else(|e| e.into_inner());
            let changed = slot.as_ref() != Some(&fresh);
            *slot = Some(fresh.clone());
            changed
        };
        if changed {
            let raw = NOTIFY_HWND.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as _)),
                        crate::tab::POLICY_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
        (fresh, changed)
    }

    pub fn current() -> Policy {
        refresh().0
    }

    pub struct PolicyInherit;
    pub struct InheritGuard;

    pub fn capture_for_worker() -> PolicyInherit {
        PolicyInherit
    }

    pub fn install_for_worker(_inherit: PolicyInherit) -> InheritGuard {
        InheritGuard
    }
}

#[cfg(test)]
mod imp {
    use super::*;
    use screenz_win::policy::PolicySource;
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use windows::Win32::Foundation::HWND;

    pub(super) struct ThreadPolicyState {
        pub(super) source: Option<PolicySource>,
        pub(super) cache: Policy,
        pub(super) fresh_reads: Arc<AtomicUsize>,
    }

    impl Default for ThreadPolicyState {
        fn default() -> Self {
            Self {
                source: None,
                cache: Policy::default(),
                fresh_reads: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    thread_local! {
        pub(super) static THREAD_STATE: RefCell<ThreadPolicyState> = RefCell::new(ThreadPolicyState::default());
    }

    pub fn set_notify_hwnd(_hwnd: HWND) {}

    pub fn cached() -> Policy {
        THREAD_STATE.with(|s| s.borrow().cache.clone())
    }

    pub fn refresh() -> (Policy, bool) {
        let (source, counter) = THREAD_STATE.with(|s| {
            let b = s.borrow();
            (b.source.clone(), Arc::clone(&b.fresh_reads))
        });
        counter.fetch_add(1, Ordering::AcqRel);
        let fresh = match source {
            Some(src) => src.read(),
            None => Policy::default(),
        };
        let changed = THREAD_STATE.with(|s| {
            let mut b = s.borrow_mut();
            let changed = b.cache != fresh;
            b.cache = fresh.clone();
            changed
        });
        (fresh, changed)
    }

    pub fn current() -> Policy {
        refresh().0
    }

    pub struct PolicyInherit {
        source: Option<PolicySource>,
        cache: Policy,
        fresh_reads: Arc<AtomicUsize>,
    }

    pub struct InheritGuard {
        prior: Option<ThreadPolicyState>,
    }

    impl Drop for InheritGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.prior.take() {
                THREAD_STATE.with(|s| {
                    *s.borrow_mut() = prev;
                });
            }
        }
    }

    pub fn capture_for_worker() -> PolicyInherit {
        THREAD_STATE.with(|s| {
            let b = s.borrow();
            PolicyInherit {
                source: b.source.clone(),
                cache: b.cache.clone(),
                fresh_reads: Arc::clone(&b.fresh_reads),
            }
        })
    }

    pub fn install_for_worker(inherit: PolicyInherit) -> InheritGuard {
        let prior = THREAD_STATE.with(|s| {
            std::mem::replace(
                &mut *s.borrow_mut(),
                ThreadPolicyState {
                    source: inherit.source,
                    cache: inherit.cache,
                    fresh_reads: inherit.fresh_reads,
                },
            )
        });
        InheritGuard { prior: Some(prior) }
    }
}

pub use imp::{cached, capture_for_worker, current, install_for_worker, refresh, set_notify_hwnd};

#[cfg(test)]
pub mod test_support {
    use super::imp::{THREAD_STATE, ThreadPolicyState};
    use screenz_core::policy::{Policy, PolicyHive};
    use screenz_win::policy::PolicySource;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };
    use windows::{
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_WOW64_64KEY, KEY_WRITE, REG_DWORD,
                REG_OPTION_NON_VOLATILE, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
                RegDeleteTreeW, RegSetValueExW,
            },
        },
        core::HSTRING,
    };

    /// Returns the number of fresh registry reads made on this test thread (and any worker threads
    /// spawned while its guard/state was active).
    pub fn fresh_read_count() -> usize {
        THREAD_STATE.with(|s| s.borrow().fresh_reads.load(Ordering::Acquire))
    }

    /// Resets this test thread's fresh registry read counter to zero.
    pub fn reset_fresh_read_count() {
        THREAD_STATE.with(|s| s.borrow().fresh_reads.store(0, Ordering::Release));
    }

    /// Sets this test thread's cached policy directly without performing a registry read.
    pub fn set_cached_for_test(policy: Policy) {
        THREAD_STATE.with(|s| {
            s.borrow_mut().cache = policy;
        });
    }

    /// RAII guard that binds this test thread (and workers inheriting it via [`super::capture_for_worker`])
    /// to an isolated registry root under `HKCU\Software\Screenz.Test\policy-test-<pid>-gui-<n>` and
    /// deletes that key on drop. Unrelated parallel test threads are never affected.
    pub struct TestPolicyGuard {
        root_subkey: String,
        prior: Option<ThreadPolicyState>,
    }

    impl TestPolicyGuard {
        pub fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let root_subkey = format!(
                r"Software\Screenz.Test\policy-test-{}-gui-{n}",
                std::process::id()
            );
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&root_subkey));
            }
            let prior = THREAD_STATE.with(|s| {
                std::mem::replace(
                    &mut *s.borrow_mut(),
                    ThreadPolicyState {
                        source: Some(PolicySource::TestRoot(root_subkey.clone())),
                        cache: Policy::default(),
                        fresh_reads: Arc::new(AtomicUsize::new(0)),
                    },
                )
            });
            Self {
                root_subkey,
                prior: Some(prior),
            }
        }

        pub fn set_raw(&self, hive: PolicyHive, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) {
            let sub = format!(r"{}\{}", self.root_subkey, hive.as_str());
            let mut hkey = HKEY::default();
            let st = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(&sub),
                    Some(0),
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE | KEY_WOW64_64KEY,
                    None,
                    &mut hkey,
                    None,
                )
            };
            assert_eq!(st, ERROR_SUCCESS, "RegCreateKeyExW failed for {sub}");
            let set =
                unsafe { RegSetValueExW(hkey, &HSTRING::from(name), Some(0), ty, Some(data)) };
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            assert_eq!(set, ERROR_SUCCESS, "RegSetValueExW failed for {name}");
        }

        pub fn set_dword(&self, hive: PolicyHive, name: &str, value: u32) {
            self.set_raw(hive, name, REG_DWORD, &value.to_le_bytes());
        }

        #[allow(dead_code)]
        pub fn clear_hive(&self, hive: PolicyHive) {
            let sub = format!(r"{}\{}", self.root_subkey, hive.as_str());
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&sub));
            }
        }
    }

    impl Drop for TestPolicyGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.prior.take() {
                THREAD_STATE.with(|s| {
                    *s.borrow_mut() = prev;
                });
            }
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.root_subkey));
            }
        }
    }

    #[test]
    fn default_test_source_without_guard_returns_empty_without_registry_access() {
        let has_source = THREAD_STATE.with(|s| s.borrow().source.is_some());
        assert!(
            !has_source,
            "fresh test thread must start with no registry source installed"
        );
        let p = super::current();
        assert_eq!(p, Policy::default());
        assert_eq!(super::cached(), Policy::default());
        assert!(!p.any());
    }

    #[test]
    #[ignore = "release measurement of policy read cost and hotkey-to-overlay latency"]
    fn measure_policy_read_and_hotkey_to_overlay() -> crate::Result<()> {
        use screenz_core::summarize;
        use screenz_win::{
            CaptureEngine, EngineConfig, MessagePump, OverlayConfig, OverlayScene, OverlaySurface,
            PumpStatus, QpcClock,
        };
        use std::time::{Duration, Instant};

        let clock = QpcClock::new()?;

        // 1. Cold first policy read (GUI startup cost).
        let t0 = clock.now();
        let cold = screenz_win::policy::read_policy();
        let cold_ms = clock.since_ms(t0);
        std::hint::black_box(&cold);

        // 2. Median of 1,000 system policy reads.
        let mut sys_samples = Vec::with_capacity(1000);
        for _ in 0..1000 {
            let s = clock.now();
            let p = screenz_win::policy::read_policy();
            let elapsed = clock.since_ms(s);
            std::hint::black_box(&p);
            sys_samples.push(elapsed);
        }
        let sys_sum = summarize(&sys_samples).unwrap();

        // 3. Median of 1,000 populated-key policy reads (all 6 values present in test root).
        let guard = TestPolicyGuard::new();
        guard.set_dword(PolicyHive::Hklm, "DisableSharing", 1);
        guard.set_dword(PolicyHive::Hklm, "DisableAgentServer", 1);
        guard.set_dword(PolicyHive::Hklm, "DisableCli", 0);
        guard.set_dword(PolicyHive::Hklm, "DisableUpdateCheck", 1);
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxItems", 500);
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxMegabytes", 512);
        let mut pop_samples = Vec::with_capacity(1000);
        for _ in 0..1000 {
            let s = clock.now();
            let p = crate::policy::current();
            let elapsed = clock.since_ms(s);
            std::hint::black_box(&p);
            pop_samples.push(elapsed);
        }
        let pop_sum = summarize(&pop_samples).unwrap();
        drop(guard);

        // 4. Hotkey-to-overlay offscreen median: 20 runs x 3 rounds (plain capture).
        let mut engine = CaptureEngine::new(EngineConfig::default())?;
        let mut pump = MessagePump::new()?;
        let wait_end = Instant::now() + Duration::from_secs(5);
        while !engine.all_displays_ready() {
            assert!(Instant::now() < wait_end);
            assert_ne!(
                pump.step(&mut engine, Duration::from_micros(250))?,
                PumpStatus::Quit
            );
        }
        let display = engine
            .displays()
            .into_iter()
            .find(|d| d.is_primary)
            .ok_or("no primary display")?;
        let overlay = engine.create_overlay(
            &display.device_name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..OverlayConfig::default()
            },
        )?;

        println!(
            "MEASURE policy_cold_first_read_ms={cold_ms:.4} ({:.1} us)",
            cold_ms * 1000.0
        );
        println!(
            "MEASURE policy_system_1000_median_ms={:.4} ({:.1} us) p95_ms={:.4}",
            sys_sum.median,
            sys_sum.median * 1000.0,
            sys_sum.p95
        );
        println!(
            "MEASURE policy_populated_1000_median_ms={:.4} ({:.1} us) p95_ms={:.4}",
            pop_sum.median,
            pop_sum.median * 1000.0,
            pop_sum.p95
        );

        let mut round_medians = Vec::with_capacity(3);
        for round in 1..=3 {
            let mut overlay_samples = Vec::with_capacity(20);
            for n in 0..23 {
                let can_end = Instant::now() + Duration::from_secs(3);
                while !engine.overlay_can_present(overlay)? {
                    assert!(Instant::now() < can_end);
                    let wait = engine.overlay_wait(overlay)?;
                    let _ = pump.step(&mut engine, wait)?;
                }
                let start = clock.now();
                let id = engine.trigger_desktop(&display.device_name)?;
                while !engine.stage_overlay(overlay, id, &OverlayScene::default())? {
                    let wait = engine.overlay_wait(overlay)?;
                    let _ = pump.step(&mut engine, wait)?;
                }
                while !engine.overlay_draw_completed(overlay)? {
                    let wait = engine.overlay_wait(overlay)?;
                    let _ = pump.step(&mut engine, wait)?;
                }
                let elapsed = clock.since_ms(start);
                engine.end_capture(id)?;
                if n >= 3 {
                    overlay_samples.push(elapsed);
                }
            }
            let ov_sum = summarize(&overlay_samples).unwrap();
            round_medians.push(ov_sum.median);
            println!(
                "MEASURE hotkey_to_overlay_round{round}_20_median_ms={:.3} p95_ms={:.3}",
                ov_sum.median, ov_sum.p95
            );
        }
        let overall = summarize(&round_medians).unwrap();
        println!(
            "MEASURE hotkey_to_overlay_3rounds_median_of_medians_ms={:.3}",
            overall.median
        );
        Ok(())
    }
}
