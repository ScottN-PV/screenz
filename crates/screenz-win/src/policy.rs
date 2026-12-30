//! Read-only Windows Registry reader for Screenz IT administrator policies.
//!
//! Reads `Software\Policies\Screenz` from `HKLM` and `HKCU` in the 64-bit registry view
//! (`KEY_READ | KEY_WOW64_64KEY`). Never creates, modifies, or deletes any policy key.

use screenz_core::policy::{
    POLICY_SUBKEY, Policy, PolicyHive, RawPolicyKey, RawPolicyValue, VAL_DISABLE_AGENT_SERVER,
    VAL_DISABLE_CLI, VAL_DISABLE_SHARING, VAL_DISABLE_UPDATE_CHECK, VAL_HISTORY_MAX_ITEMS,
    VAL_HISTORY_MAX_MEGABYTES,
};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD,
            REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
        },
    },
    core::HSTRING,
};

/// Selects where policy values are read from. Shipped binaries always use [`PolicySource::System`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PolicySource {
    /// Production Windows policy keys: `HKLM\Software\Policies\Screenz` and `HKCU\Software\Policies\Screenz`.
    #[default]
    System,
    /// Isolated test root under `HKCU\<root>\HKLM` and `HKCU\<root>\HKCU` so tests never touch
    /// `HKLM\Software\Policies` or `HKCU\Software\Policies`.
    TestRoot(String),
}

impl PolicySource {
    /// Reads the effective administrator policy from this source.
    pub fn read(&self) -> Policy {
        match self {
            Self::System => read_policy(),
            Self::TestRoot(root) => read_policy_from_test_root(root),
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed once here.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn query_raw_value(hkey: HKEY, name: &str) -> RawPolicyValue {
    let wname = HSTRING::from(name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 4];
    let mut len = buf.len() as u32;
    // SAFETY: `hkey` is a valid open registry key handle, `wname` is NUL-terminated UTF-16,
    // and `buf`/`len` point to valid writable 4-byte storage.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            &wname,
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        RawPolicyValue::Absent
    } else if status == ERROR_SUCCESS {
        if value_type == REG_DWORD && len == 4 {
            RawPolicyValue::Dword(u32::from_le_bytes(buf))
        } else {
            RawPolicyValue::Other
        }
    } else if status == ERROR_MORE_DATA {
        // Value exists and is larger than 4 bytes (e.g. REG_QWORD, REG_SZ, larger REG_BINARY).
        RawPolicyValue::Other
    } else {
        RawPolicyValue::ReadError
    }
}

/// Reads all Screenz policy values from one `(root, subkey)` in the 64-bit view, read-only.
pub fn read_raw_hive_key(root: HKEY, subkey: &str) -> RawPolicyKey {
    let wsub = HSTRING::from(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: `root` is a valid predefined or open HKEY, `wsub` is NUL-terminated UTF-16,
    // and `hkey` receives the opened handle on `ERROR_SUCCESS`.
    let status =
        unsafe { RegOpenKeyExW(root, &wsub, Some(0), KEY_READ | KEY_WOW64_64KEY, &mut hkey) };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return RawPolicyKey::default();
    }
    if status != ERROR_SUCCESS {
        return RawPolicyKey {
            key_read_error: true,
            ..Default::default()
        };
    }
    let _guard = RegKeyGuard(hkey);
    RawPolicyKey {
        key_read_error: false,
        disable_sharing: query_raw_value(hkey, VAL_DISABLE_SHARING),
        disable_agent_server: query_raw_value(hkey, VAL_DISABLE_AGENT_SERVER),
        disable_cli: query_raw_value(hkey, VAL_DISABLE_CLI),
        disable_update_check: query_raw_value(hkey, VAL_DISABLE_UPDATE_CHECK),
        history_max_items: query_raw_value(hkey, VAL_HISTORY_MAX_ITEMS),
        history_max_megabytes: query_raw_value(hkey, VAL_HISTORY_MAX_MEGABYTES),
    }
}

/// Reads the effective policy from an arbitrary list of `(PolicyHive, HKEY, subkey)` entries.
pub fn read_policy_from(targets: &[(PolicyHive, HKEY, &str)]) -> Policy {
    let mut raw = Vec::with_capacity(targets.len());
    for &(hive, root, subkey) in targets {
        raw.push((hive, read_raw_hive_key(root, subkey)));
    }
    Policy::from_hives(&raw)
}

/// Reads the effective policy from the standard Windows policy locations
/// (`HKLM\Software\Policies\Screenz` and `HKCU\Software\Policies\Screenz`).
pub fn read_policy() -> Policy {
    read_policy_from(&[
        (PolicyHive::Hklm, HKEY_LOCAL_MACHINE, POLICY_SUBKEY),
        (PolicyHive::Hkcu, HKEY_CURRENT_USER, POLICY_SUBKEY),
    ])
}

/// Reads the effective policy from an injected test root under `HKCU\<root>\HKLM` and
/// `HKCU\<root>\HKCU`.
pub fn read_policy_from_test_root(root_subkey: &str) -> Policy {
    let hklm_sub = format!(r"{root_subkey}\HKLM");
    let hkcu_sub = format!(r"{root_subkey}\HKCU");
    read_policy_from(&[
        (PolicyHive::Hklm, HKEY_CURRENT_USER, &hklm_sub),
        (PolicyHive::Hkcu, HKEY_CURRENT_USER, &hkcu_sub),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenz_core::policy::{BoolPolicyState, LimitPolicyState};
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::{
        Win32::System::Registry::{
            KEY_WRITE, REG_BINARY, REG_NONE, REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ,
            RegCreateKeyExW, RegDeleteTreeW, RegEnumKeyExW, RegSetValueExW,
        },
        core::PWSTR,
    };

    const TEST_PARENT: &str = r"Software\Screenz.Test";

    struct TestPolicyRoot {
        root_subkey: String,
    }

    impl TestPolicyRoot {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let root_subkey = format!(r"{TEST_PARENT}\policy-test-{}-{n}", std::process::id());
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&root_subkey)) };
            Self { root_subkey }
        }

        fn hive_subkey(&self, hive: PolicyHive) -> String {
            format!(r"{}\{}", self.root_subkey, hive.as_str())
        }

        fn set_raw(&self, hive: PolicyHive, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) {
            let sub = self.hive_subkey(hive);
            let mut hkey = HKEY::default();
            let status = unsafe {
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
            assert_eq!(status, ERROR_SUCCESS, "RegCreateKeyExW failed for {sub}");
            let _guard = RegKeyGuard(hkey);
            let set_status =
                unsafe { RegSetValueExW(hkey, &HSTRING::from(name), Some(0), ty, Some(data)) };
            assert_eq!(
                set_status, ERROR_SUCCESS,
                "RegSetValueExW failed for {name}"
            );
        }

        fn set_dword(&self, hive: PolicyHive, name: &str, val: u32) {
            self.set_raw(hive, name, REG_DWORD, &val.to_le_bytes());
        }

        fn read(&self) -> Policy {
            PolicySource::TestRoot(self.root_subkey.clone()).read()
        }
    }

    impl Drop for TestPolicyRoot {
        fn drop(&mut self) {
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.root_subkey));
            }
        }
    }

    fn list_policy_test_children_for_pid() -> Vec<String> {
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(TEST_PARENT),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if status != ERROR_SUCCESS {
            return Vec::new();
        }
        let _guard = RegKeyGuard(hkey);
        let prefix = format!("policy-test-{}-", std::process::id());
        let mut found = Vec::new();
        let mut idx = 0u32;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let st = unsafe {
                RegEnumKeyExW(
                    hkey,
                    idx,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if st != ERROR_SUCCESS {
                break;
            }
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            if name.starts_with(&prefix) {
                found.push(name);
            }
            idx += 1;
        }
        found
    }

    #[test]
    fn registry_policy_reader_handles_all_value_types_missing_keys_and_cleans_up_on_panic() {
        // 1. Missing key -> all unrestricted, none invalid, not unreadable.
        {
            let root = TestPolicyRoot::new();
            let p = root.read();
            assert!(!p.any());
            assert!(!p.unreadable);
            assert!(p.invalid.is_empty());
            assert_eq!(p.sharing_detail.state, BoolPolicyState::Off);
            assert_eq!(p.sharing_detail.source, None);
        }

        // 2. Valid REG_DWORD values across both hives, plus wrong types:
        //    REG_SZ "1", REG_QWORD, REG_BINARY (3 bytes), empty REG_NONE value.
        {
            let root = TestPolicyRoot::new();
            // REG_DWORD 1 on HKLM -> restricted.
            root.set_dword(PolicyHive::Hklm, VAL_DISABLE_SHARING, 1);
            // REG_SZ "1" on HKCU -> Other -> restricted + invalid.
            let sz_one: Vec<u8> = "1\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
            root.set_raw(PolicyHive::Hkcu, VAL_DISABLE_AGENT_SERVER, REG_SZ, &sz_one);
            // REG_QWORD 0 on HKLM -> Other -> restricted + invalid (fails closed).
            root.set_raw(
                PolicyHive::Hklm,
                VAL_DISABLE_CLI,
                REG_QWORD,
                &0u64.to_le_bytes(),
            );
            // REG_BINARY of 3 bytes on HKCU -> Other -> restricted + invalid.
            root.set_raw(
                PolicyHive::Hkcu,
                VAL_DISABLE_UPDATE_CHECK,
                REG_BINARY,
                &[1, 2, 3],
            );
            // Empty value (0 bytes REG_NONE) on HKLM for HistoryMaxItems -> Other -> invalid, ignored.
            root.set_raw(PolicyHive::Hklm, VAL_HISTORY_MAX_ITEMS, REG_NONE, &[]);
            // Valid REG_DWORD on HKCU for HistoryMaxItems -> valid wins, HKLM invalid still recorded.
            root.set_dword(PolicyHive::Hkcu, VAL_HISTORY_MAX_ITEMS, 500);
            // Valid REG_DWORD on both hives for HistoryMaxMegabytes -> lower wins (128 < 512).
            root.set_dword(PolicyHive::Hklm, VAL_HISTORY_MAX_MEGABYTES, 512);
            root.set_dword(PolicyHive::Hkcu, VAL_HISTORY_MAX_MEGABYTES, 128);

            let p = root.read();
            assert!(p.any());
            assert!(!p.unreadable);
            assert!(p.disable_sharing);
            assert_eq!(p.sharing_detail.source, Some(PolicyHive::Hklm));
            assert!(p.disable_agent_server);
            assert_eq!(p.agent_server_detail.source, Some(PolicyHive::Hkcu));
            assert!(p.disable_cli);
            assert_eq!(p.cli_detail.source, Some(PolicyHive::Hklm));
            assert!(p.disable_update_check);
            assert_eq!(p.update_check_detail.source, Some(PolicyHive::Hkcu));
            assert_eq!(p.history_max_items, Some(500));
            assert_eq!(
                p.history_max_items_detail.state,
                LimitPolicyState::Valid(500)
            );
            assert_eq!(p.history_max_items_detail.source, Some(PolicyHive::Hkcu));
            assert_eq!(p.history_max_bytes, Some(128 * 1024 * 1024));
            assert_eq!(
                p.history_max_megabytes_detail.state,
                LimitPolicyState::Valid(128)
            );
            assert_eq!(
                p.history_max_megabytes_detail.source,
                Some(PolicyHive::Hkcu)
            );
            assert!(p.invalid.contains(&VAL_DISABLE_AGENT_SERVER));
            assert!(p.invalid.contains(&VAL_DISABLE_CLI));
            assert!(p.invalid.contains(&VAL_DISABLE_UPDATE_CHECK));
            assert!(p.invalid.contains(&VAL_HISTORY_MAX_ITEMS));
            assert!(!p.invalid.contains(&VAL_DISABLE_SHARING));
            assert!(!p.invalid.contains(&VAL_HISTORY_MAX_MEGABYTES));
        }

        // 3. Drop guard removes the test key even when a panic unwinds.
        let panic_res = std::panic::catch_unwind(|| {
            let root = TestPolicyRoot::new();
            root.set_dword(PolicyHive::Hklm, VAL_DISABLE_SHARING, 1);
            assert!(root.read().disable_sharing);
            panic!("intentional unwind to verify drop guard cleanup");
        });
        assert!(panic_res.is_err());

        // 4. Verify zero policy-test-<pid>-* children remain under HKCU\Software\Screenz.Test.
        assert!(
            list_policy_test_children_for_pid().is_empty(),
            "test policy keys leaked under HKCU\\Software\\Screenz.Test"
        );
    }
}
