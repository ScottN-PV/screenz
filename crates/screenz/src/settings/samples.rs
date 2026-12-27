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
