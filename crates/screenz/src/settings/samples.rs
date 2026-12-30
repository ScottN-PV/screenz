use super::*;
use crate::history::codec::{Codec, Format};
use screenz_core::Rect;
pub(super) fn model(page: usize) -> Model {
    let screens = (0..2)
        .map(|i| {
            let bounds = Rect::new(i * 1920, 0, 1920, 1080);
            Screen {
                name: format!("sample {i}"),
                bounds,
                work: bounds,
                dpi: if i == 0 { 144 } else { 96 },
            }
        })
        .collect();
    let c = Config {
        zones: [true; 3],
        ..Config::default()
    };
    Model {
        data: Snapshot {
            c,
            displays: screens,
            conflicts: [false; 3],
            repair: false,
            shared: Default::default(),
            policy: crate::policy::Policy::default(),
        },
        page,
        status: Status::On,
        icons: [false, false, true],
        notice: String::new(),
        editing: None,
        share_cred_hint: None,
        share_cred_loaded: true,
        share_draft_ak: String::new(),
        share_draft_sk: crate::share::crypto::SecretString::default(),
        share_test_note: Arc::new(std::sync::Mutex::new(String::new())),
    }
}
#[test]
fn controls_fit_at_all_scales() -> Result<()> {
    let states = [
        crate::update::Status::default(),
        crate::update::Status {
            version: "0.9.1".into(),
            notes: "Faster background checks.\nImproved update rollback safety.".into(),
            last: "2026-12-16 14:30".into(),
            notice: "Save your captures first.".into(),
            notice_global: true,
        },
    ];
    for state in states {
        let _status = crate::update::set_status_for_test(state);
        for page in 0..PAGES.len() {
            let mut m = model(page);
            for damaged in [false, true] {
                m.data.c.history_error = damaged;
                m.data.c.retention = !damaged;
                let p = m.page();
                if !p.note.is_empty() {
                    assert!(p.y <= H - 48 - 46 - 6);
                }
                for dpi in [96, 120, 144, 168, 192] {
                    let d = |x| crate::geometry::scaled(x, dpi);
                    let frame = p.paint(&m, dpi)?;
                    for (n, item) in p.items.iter().enumerate() {
                        let r = item.area;
                        assert!(!item.name.trim().is_empty());
                        assert!(
                            r.x >= 0
                                && r.y >= 0
                                && d(r.right()) <= frame.w
                                && d(r.bottom()) <= frame.h
                        );
                        for other in &p.items[..n] {
                            let a = other.area;
                            assert!(
                                r.x >= a.right()
                                    || r.y >= a.bottom()
                                    || a.x >= r.right()
                                    || a.y >= r.bottom(),
                                "{:?} {:?}",
                                item.action,
                                other.action
                            );
                        }
                    }
                    assert_eq!(
                        p.items.iter().any(|v| v.action == Repair),
                        damaged && page == PAGE_HISTORY
                    );
                    if page == PAGE_HELP {
                        assert!(p.has_row(
                            "Help and problem reports",
                            "Questions and ideas go to Discussions. Report a bug that you can reproduce with the bug form.\nOne person reads reports, often once a week. The form opens in your browser\nwith your Screenz version, Windows version, and display setup filled in."
                        ));
                        assert!(p.items.iter().any(|v| v.action == OpenHelpPage));
                        assert!(p.items.iter().any(|v| v.action == ReportBug));
                        assert!(
                            p.y <= H - 48 - 46 - 6,
                            "Help page must leave room for notice banner (y={})",
                            p.y
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn policy_settings_pages_lock_controls_show_notices_and_fit_at_all_scales() -> Result<()> {
    let policy = crate::policy::Policy {
        disable_sharing: true,
        disable_agent_server: true,
        disable_update_check: true,
        history_max_items: Some(50),
        history_max_bytes: Some(128 << 20),
        ..Default::default()
    };
    assert!(policy.any());

    let _status = crate::update::set_status_for_test(crate::update::Status {
        version: "9.9.9".into(),
        notes: "Should be hidden when updates are managed.".into(),
        ..Default::default()
    });

    // Sharing page: notice on top and all sharing controls locked.
    let mut m_share = model(PAGE_SHARING);
    m_share.data.c.share.enabled = true;
    m_share.data.c.share.capture_and_share = true;
    m_share.data.policy = policy.clone();
    let p_share = m_share.page();
    assert_eq!(p_share.subtitle, crate::policy::SHARING_DISABLED_MESSAGE);
    let share_items: Vec<_> = p_share
        .items
        .iter()
        .filter(|i| !matches!(i.action, Nav(_)))
        .collect();
    assert!(!share_items.is_empty());
    assert!(share_items.iter().all(|i| i.disabled));

    // AI agents page: MCP switch shown Off and locked, with notice.
    let mut m_ai = model(PAGE_AI_AGENTS);
    m_ai.data.c.mcp_enabled = true;
    m_ai.data.policy = policy.clone();
    let p_ai = m_ai.page();
    assert_eq!(p_ai.subtitle, crate::policy::AGENT_SERVER_DISABLED_MESSAGE);
    let mcp_item = p_ai
        .items
        .iter()
        .find(|i| i.action == McpEnable)
        .expect("McpEnable item");
    assert!(mcp_item.disabled);
    assert!(matches!(mcp_item.style, draw::Style::Toggle(false)));

    // Updates page: notice shown, Check and AutoCheck locked, Install button omitted.
    let mut m_upd = model(PAGE_UPDATES);
    m_upd.data.c.updates = true;
    m_upd.data.policy = policy.clone();
    let p_upd = m_upd.page();
    assert_eq!(p_upd.subtitle, crate::policy::UPDATES_MANAGED_MESSAGE);
    assert!(!p_upd.items.iter().any(|i| i.action == Install));
    for act in [Check, AutoCheck] {
        let item = p_upd.items.iter().find(|i| i.action == act).unwrap();
        assert!(item.disabled, "{act:?} must be locked");
    }

    // History page: shows effective capped limits and notice.
    let mut m_hist = model(PAGE_HISTORY);
    m_hist.data.policy = policy.clone();
    let p_hist = m_hist.page();
    assert_eq!(p_hist.subtitle, crate::policy::HISTORY_MANAGED_MESSAGE);
    let items_field = p_hist
        .items
        .iter()
        .find(|i| i.action == Limit(true))
        .unwrap();
    let bytes_field = p_hist
        .items
        .iter()
        .find(|i| i.action == Limit(false))
        .unwrap();
    assert!(items_field.name.contains("50"), "got {}", items_field.name);
    assert!(
        bytes_field.name.contains("128 MB"),
        "got {}",
        bytes_field.name
    );

    // History page with damaged config + policy limit: enforces policy limit and shows effective caps.
    let mut m_hist_dmg = model(PAGE_HISTORY);
    m_hist_dmg.data.c.history_error = true;
    m_hist_dmg.data.c.retention = false;
    m_hist_dmg.data.policy = policy.clone();
    let p_hist_dmg = m_hist_dmg.page();
    assert_eq!(p_hist_dmg.subtitle, crate::policy::HISTORY_MANAGED_MESSAGE);
    assert!(p_hist_dmg.has_row(
        "Settings damaged",
        "Organization History limit is active. Restore defaults to repair your own settings."
    ));
    assert!(!p_hist_dmg.has_row(
        "Settings damaged",
        "Organization History limit cannot be applied until settings are repaired. Restore defaults to repair settings."
    ));
    let dmg_items = p_hist_dmg
        .items
        .iter()
        .find(|i| i.action == Limit(true))
        .unwrap();
    let dmg_bytes = p_hist_dmg
        .items
        .iter()
        .find(|i| i.action == Limit(false))
        .unwrap();
    assert!(dmg_items.name.contains("50"), "got {}", dmg_items.name);
    assert!(dmg_bytes.name.contains("128 MB"), "got {}", dmg_bytes.name);
    for dpi in [96, 120, 144, 168, 192] {
        let _ = p_hist_dmg.paint(&m_hist_dmg, dpi)?;
    }

    // Damaged config + single-dimension policy: shows policy dim & "No limit" on unset dim.
    let mut m_hist_dmg_bytes = model(PAGE_HISTORY);
    m_hist_dmg_bytes.data.c.retention = false;
    m_hist_dmg_bytes.data.policy = crate::policy::Policy {
        history_max_bytes: Some(64 * 1024 * 1024),
        ..Default::default()
    };
    let p_hist_dmg_bytes = m_hist_dmg_bytes.page();
    assert_eq!(
        p_hist_dmg_bytes.subtitle,
        crate::policy::HISTORY_MANAGED_MESSAGE
    );
    let dmg_only_items = p_hist_dmg_bytes
        .items
        .iter()
        .find(|i| i.action == Limit(true))
        .unwrap();
    let dmg_only_bytes = p_hist_dmg_bytes
        .items
        .iter()
        .find(|i| i.action == Limit(false))
        .unwrap();
    assert!(
        dmg_only_items.name.contains("No limit"),
        "got {}",
        dmg_only_items.name
    );
    assert!(
        dmg_only_bytes.name.contains("64 MB"),
        "got {}",
        dmg_only_bytes.name
    );

    // History page with History off + single-dimension policy: shows policy dim & "No limit" on unset dim.
    let mut m_hist_off = model(PAGE_HISTORY);
    m_hist_off.data.c.history = false;
    m_hist_off.data.policy = crate::policy::Policy {
        history_max_items: Some(75),
        ..Default::default()
    };
    let p_hist_off = m_hist_off.page();
    assert_eq!(p_hist_off.subtitle, crate::policy::HISTORY_MANAGED_MESSAGE);
    let off_items = p_hist_off
        .items
        .iter()
        .find(|i| i.action == Limit(true))
        .unwrap();
    let off_bytes = p_hist_off
        .items
        .iter()
        .find(|i| i.action == Limit(false))
        .unwrap();
    assert!(off_items.name.contains("75"), "got {}", off_items.name);
    assert!(
        off_bytes.name.contains("No limit"),
        "got {}",
        off_bytes.name
    );

    // History page with LimitReview::Paused + active policy must never say "Automatic removal is off".
    let mut p_paused = Page::new(PAGE_HISTORY);
    history::draw(
        &mut p_paused,
        &Config::default(),
        false,
        crate::history::LimitReview::Paused,
        crate::history::ocr::OcrAvailability::Available,
        &policy,
    );
    assert!(p_paused.has_row(
        "Review limits",
        "Organization History limit is active. Review your file limits to lower them further."
    ));
    assert!(!p_paused.has_row(
        "Review limits",
        "Automatic removal is off until you confirm the limits."
    ));

    // About page: shows organization policy line when Policy::any(), and fits at all scales.
    let mut m_about = model(PAGE_ABOUT);
    m_about.data.policy = policy.clone();
    let p_about = m_about.page();
    assert!(p_about.has_row("Organization policy", crate::policy::ABOUT_MANAGED_MESSAGE));
    assert!(
        p_about.y <= H - 48 - 46 - 6,
        "About page with policy row must leave room for notice banner (y={})",
        p_about.y
    );

    // Every page paints cleanly with zero overlap at 96..192 DPI with policy active.
    for page_idx in 0..PAGES.len() {
        let mut m = model(page_idx);
        m.data.policy = policy.clone();
        let p = m.page();
        for dpi in [96, 120, 144, 168, 192] {
            let d = |x| crate::geometry::scaled(x, dpi);
            let frame = p.paint(&m, dpi)?;
            for (n, item) in p.items.iter().enumerate() {
                let r = item.area;
                assert!(
                    r.x >= 0 && r.y >= 0 && d(r.right()) <= frame.w && d(r.bottom()) <= frame.h
                );
                for other in &p.items[..n] {
                    let a = other.area;
                    assert!(
                        r.x >= a.right()
                            || r.y >= a.bottom()
                            || a.x >= r.right()
                            || a.y >= r.bottom()
                    );
                }
            }
        }
    }
    Ok(())
}
#[test]
#[ignore = "write the synthetic Settings page samples"]
fn render_settings_pages() -> Result<()> {
    let codec = Codec::new()?;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    for dpi in [96, 144, 192] {
        for (i, name) in [
            "open-with",
            "capture",
            "widget",
            "sound",
            "history",
            "sharing",
            "ai-agents",
            "updates",
            "help",
            "about",
        ]
        .iter()
        .enumerate()
        {
            if dpi == 192 && !matches!(i, PAGE_HELP | PAGE_ABOUT) {
                continue;
            }
            let _status = if i == PAGE_UPDATES {
                crate::update::set_status_for_test(crate::update::Status {
                    version: "0.12.0".into(),
                    notes: "Welcome page and Help for new users. Screenz now works on rotated screens. Small corrections.".into(),
                    last: "2026-12-18 04:00".into(),
                    notice: String::new(),
                    notice_global: false,
                })
            } else {
                crate::update::set_status_for_test(crate::update::Status::default())
            };
            let m = model(i);
            let img = m.page().paint(&m, dpi)?.snapshot()?;
            std::fs::write(
                path.join(format!("settings-{name}-{}.png", dpi * 100 / 96)),
                codec.encode(&img, Format::Png, false)?,
            )?;
        }
    }
    Ok(())
}
#[test]
#[ignore = "write the synthetic Settings AI agents page samples at 100% and 150%"]
fn render_ai_agents_samples() -> Result<()> {
    let codec = Codec::new()?;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    let _status = crate::update::set_status_for_test(crate::update::Status::default());
    for dpi in [96, 144] {
        let m = model(PAGE_AI_AGENTS);
        let img = m.page().paint(&m, dpi)?.snapshot()?;
        std::fs::write(
            path.join(format!("settings-ai-agents-{}.png", dpi * 100 / 96)),
            codec.encode(&img, Format::Png, false)?,
        )?;
    }
    Ok(())
}
