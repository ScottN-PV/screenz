use super::*;
use crate::history::{LimitReview, Limits, ocr::OcrAvailability};

pub(super) fn current(c: &Config, review: LimitReview) -> Limits {
    match review {
        LimitReview::Active(limits) => limits,
        _ => c.limits,
    }
}

pub fn draw(
    p: &mut Page,
    c: &Config,
    repair: bool,
    review: LimitReview,
    ocr_avail: OcrAvailability,
    policy: &crate::policy::Policy,
) {
    let raw_limits = current(c, review);
    let damaged = c.history_error || !c.retention || repair;
    let user_active = c.history && !damaged && review != LimitReview::Paused;
    let eff = policy.effective_history_limits(user_active, raw_limits.items, raw_limits.bytes);
    let policy_enforced = policy.has_history_limits();
    let policy_active = policy_enforced && (eff.forced_on || eff.items_capped || eff.bytes_capped);
    p.subtitle = if policy_active {
        crate::policy::HISTORY_MANAGED_MESSAGE
    } else {
        "Captures stay on this computer."
    };
    p.row("Keep a history", "", 72, Some((Keep, c.history)));
    p.button(OpenFolder, "Open folder", 104);
    if let Some(reason) = ocr_avail.unavailable_reason() {
        // Keep the switch visible while ON so the user can turn it OFF to delete saved text.
        let toggle = c.history_search.then_some((SearchText, true));
        p.row("Find captures by their text", reason, 68, toggle);
    } else {
        p.row(
            "Find captures by their text",
            "The text is read on this computer and stays on this computer.",
            68,
            Some((SearchText, c.history_search)),
        );
    }
    let display_items = if policy_enforced {
        eff.items
    } else {
        raw_limits.items
    };
    let display_bytes = if policy_enforced {
        eff.bytes
    } else {
        raw_limits.bytes
    };
    let label = match review {
        LimitReview::Active(_) => "Current limits",
        LimitReview::Paused => "Proposed limits",
        LimitReview::None => "Limit",
    };
    let limit_detail = if policy_active {
        "The oldest captures are removed first. Maximum set by your organization."
    } else {
        "The oldest captures are removed first."
    };
    p.row(label, limit_detail, 76, None);
    let items_text = if display_items == u64::MAX {
        "Captures   No limit".to_owned()
    } else {
        format!("Captures   {display_items}")
    };
    let size_text = if display_bytes == u64::MAX {
        "Size   No limit".to_owned()
    } else {
        let mb = display_bytes.div_ceil(1 << 20);
        if mb.is_multiple_of(1024) {
            format!("Size   {} GB", mb / 1024)
        } else {
            format!("Size   {mb} MB")
        }
    };
    p.field(Limit(true), &items_text, 476, 0, 142);
    p.field(Limit(false), &size_text, 624, 0, 140);
    if damaged {
        let detail = if policy.has_history_limits() {
            "Organization History limit is active. Restore defaults to repair your own settings."
        } else if c.history_error {
            "History is off. Restore defaults to keep new captures."
        } else {
            "Automatic removal is off. Restore defaults to repair settings."
        };
        p.row("Settings damaged", detail, 76, None);
        p.button(Repair, "Restore defaults", 134);
    } else if c.history && review == LimitReview::Paused {
        let detail = if policy_enforced {
            "Organization History limit is active. Review your file limits to lower them further."
        } else {
            "Automatic removal is off until you confirm the limits."
        };
        p.row("Review limits", detail, 76, None);
        p.button(Review, "Review limits", 134);
    } else if c.history && matches!(review, LimitReview::Active(_)) {
        p.row(
            "Limits from config.txt",
            &format!(
                "{} captures, {} MB",
                c.limits.items,
                c.limits.bytes.div_ceil(1 << 20)
            ),
            68,
            None,
        );
        p.button(Review, "Use file limits", 134);
        p.row(
            "Keep current limits",
            "Save the current limits to config.txt.",
            68,
            None,
        );
        p.button(KeepCurrent, "Keep current", 134);
    }
}

use crate::history::{
    Shared,
    files::{Folder, Key},
};
#[derive(Default)]
pub(super) struct Plan {
    pub approved: Vec<Key>,
    pub note: String,
    pub(super) revision: Option<usize>,
}
impl Plan {
    pub fn validate(&self, shared: &Shared) -> Result<()> {
        if let Some(revision) = self.revision {
            if shared.stable_revision() != Some(revision) {
                return Err("History changed. Check the limit again.".into());
            }
            if let Some(key) = *shared.pinned.lock().unwrap()
                && self.approved.contains(&key)
            {
                return Err("Close History before removing the selected capture.".into());
            }
        }
        Ok(())
    }
}
pub(super) fn plan(
    old: &Config,
    next: &mut Config,
    restore: bool,
    review: bool,
    shared: &Shared,
    folder: impl FnOnce() -> Result<Folder>,
    confirm: impl FnOnce(usize) -> bool,
) -> Result<Option<Plan>> {
    if !restore && !old.retention && (old.limits != next.limits || old.history != next.history) {
        return Err("Repair History settings before changing limits.".into());
    }
    let mut plan = Plan::default();
    if next.history
        && next.retention
        && (review || restore || !old.history || !old.retention || next.limits != old.limits)
    {
        plan.revision = Some(
            shared
                .stable_revision()
                .ok_or("Finish saving captures first.")?,
        );
        let dir = folder()?;
        if restore && let Some(confirmed) = dir.confirmed() {
            let requested = next.limits;
            next.limits.items = requested.items.max(confirmed.items);
            next.limits.bytes = requested.bytes.max(confirmed.bytes);
            if next.limits != requested {
                plan.note = "Kept the higher confirmed History limits.".into();
            }
        }
        let (total, victims) = dir.forecast(next.limits)?;
        if !victims.is_empty() {
            if restore {
                next.limits.items = next.limits.items.max(total.items);
                next.limits.bytes = next
                    .limits
                    .bytes
                    .max(total.bytes.div_ceil(1 << 20).saturating_mul(1 << 20));
                plan.note = "Limits kept high enough for all current captures.".into();
            } else {
                plan.approved = victims;
                plan.validate(shared)?;
                if !confirm(plan.approved.len()) {
                    return Ok(None);
                }
            }
            if dir.forecast(next.limits)?.1 != plan.approved {
                return Err("History changed. Check the limit again.".into());
            }
        }
        plan.validate(shared)?;
    }
    Ok(Some(plan))
}

#[test]
fn restore_keeps_higher_confirmed_limits_with_an_empty_folder() -> Result<()> {
    use crate::history::{History, files::Temp};
    for (items, mb) in [(5000, 4096), (5000, 256), (50, 4096)] {
        let tmp = Temp::new();
        let file = tmp.0.join("config.txt");
        let prior = Config::parse(&format!("history_max_items={items}\nhistory_max_mb={mb}"));
        History::in_temp_folder(&tmp.0, &prior)?.shutdown();
        // The file can disappear before Restore. Only the confirmed record is authoritative.
        let old = Config::read(&file);
        let mut next = Config::default();
        let approved = plan(
            &old,
            &mut next,
            true,
            false,
            &Shared::default(),
            || Folder::open(&tmp.0),
            |_| panic!(),
        )?
        .unwrap();
        assert!(approved.approved.is_empty());
        next.persist(&file, &old, true)?;
        let saved = Config::read(&file);
        assert_eq!(saved.limits.items, items.max(1000));
        assert_eq!(saved.limits.bytes, mb.max(2048) << 20);
        let restarted = History::in_temp_folder(&tmp.0, &saved)?;
        restarted.shutdown();
        assert_eq!(restarted.shared.limit_review(), LimitReview::None);
    }
    Ok(())
}

#[test]
fn keep_current_limits_survives_restart_and_explicit_lowering_works() -> Result<()> {
    use crate::history::{History, files::Temp};
    let tmp = Temp::new();
    let file = tmp.0.join("config.txt");
    let folder = || Folder::open(&tmp.0);
    let initial = Config::parse("history_max_items=5000\nhistory_max_mb=4096");
    let start = |c: &Config| -> Result<Arc<Shared>> {
        let h = History::in_temp_folder(&tmp.0, c)?;
        h.shutdown();
        Ok(h.shared.clone())
    };
    start(&initial)?;
    let requested = Config::read(&file);
    let shared = start(&requested)?;
    let review = shared.limit_review();
    assert_eq!(review, LimitReview::Active(initial.limits));
    assert!(shared.limits_notice.swap(false, Ordering::AcqRel));
    let mut page = Page::new(4);
    draw(
        &mut page,
        &requested,
        false,
        review,
        OcrAvailability::Available,
        &crate::policy::Policy::default(),
    );
    for (action, label) in [
        (Limit(true), "5000"),
        (Limit(false), "4 GB"),
        (KeepCurrent, "Keep current"),
        (Review, "Use file limits"),
    ] {
        assert!(
            page.items
                .iter()
                .any(|i| i.action == action && i.name.contains(label))
        );
    }
    let mut keep = requested.clone();
    keep.limits = current(&requested, review);
    let approval = plan(
        &requested,
        &mut keep,
        false,
        false,
        &shared,
        folder,
        |_| panic!(),
    )?
    .unwrap();
    assert!(approval.approved.is_empty());
    keep.persist(&file, &requested, false)?;
    shared.clear_review();
    assert!(!shared.limits_notice.load(Ordering::Acquire));
    let saved = Config::read(&file);
    assert_eq!(saved.limits, initial.limits);
    let restarted = start(&saved)?;
    assert_eq!(restarted.limit_review(), LimitReview::None);
    assert!(!restarted.limits_notice.load(Ordering::Acquire));

    std::fs::remove_file(&file)?;
    let mut h = History::in_temp_folder(&tmp.0, &requested)?;
    let approval = plan(
        &requested,
        &mut requested.clone(),
        false,
        true,
        &h.shared,
        folder,
        |_| panic!(),
    )?
    .unwrap();
    h.configure(&requested, Some(approval.approved))?;
    h.shutdown();
    assert_eq!(start(&requested)?.limit_review(), LimitReview::None);
    Ok(())
}

#[test]
fn startup_requires_authority_for_file_changes() -> Result<()> {
    use crate::history::{History, files::Temp};
    use std::fs;
    let temp = Temp::new();
    let file = temp.0.join("config.txt");
    let dir = Folder::open(&temp.0)?;
    for i in 0..1200 {
        fs::write(
            dir.path(
                Key {
                    ticks: 133000000000000000 + i,
                    width: 10,
                    height: 10,
                },
                false,
            ),
            b"x",
        )?;
    }
    let restart = || -> Result<History> {
        let c = Config::read(&file);
        History::in_temp_folder(&temp.0, &c)
    };
    let pending = || -> Result<()> {
        let h = restart()?;
        h.shutdown();
        assert_ne!(h.shared.limit_review(), LimitReview::None);
        assert_eq!(dir.scan()?.len(), 1200);
        Ok(())
    };
    pending()?;
    fs::write(&file, "history_max_items=5000")?;
    let h = restart()?;
    h.shutdown();
    assert_eq!(h.shared.limit_review(), LimitReview::None);
    fs::remove_file(&file)?;
    pending()?;
    fs::write(&file, "history_max_items=5000")?;
    let old = Config::read(&file);
    fs::write(&file, "history_max_items=1198\n# manual")?;
    let mut c = old.clone();
    c.widget = false;
    c.persist(&file, &old, false)?;
    assert_eq!(Config::read(&file).limits.items, 1198);
    pending()?;
    let record = temp.0.join("confirmed-limits.v1");
    let mut bytes = fs::read(&record)?;
    bytes[0] ^= 1;
    fs::write(&record, bytes)?;
    pending()?;
    let mut h = restart()?;
    let requested = Config::read(&file);
    let check = |yes| {
        plan(
            &requested,
            &mut requested.clone(),
            false,
            true,
            &h.shared,
            || Folder::open(&temp.0),
            |n| {
                assert_eq!(n, 2);
                yes
            },
        )
    };
    assert!(check(false)?.is_none());
    let approved = check(true)?.unwrap().approved;
    h.configure(&requested, Some(approved))?;
    h.shutdown();
    assert_eq!(dir.scan()?.len(), 1198);
    fs::write(
        dir.path(
            Key {
                ticks: 133000000000009999,
                width: 10,
                height: 10,
            },
            false,
        ),
        b"new",
    )?;
    let normal = restart()?;
    normal.shutdown();
    assert_eq!(normal.shared.limit_review(), LimitReview::None);
    assert_eq!(dir.scan()?.len(), 1198);
    fs::write(&file, "bad\0")?;
    assert!(Config::needs_repair(&file));
    let mut page = Page::new(4);
    draw(
        &mut page,
        &requested,
        true,
        LimitReview::None,
        OcrAvailability::Available,
        &crate::policy::Policy::default(),
    );
    assert!(page.items.iter().any(|item| item.action == Repair));
    Ok(())
}

#[test]
fn size_limit_counts_all_files_and_repair_protects_them() -> Result<()> {
    use crate::history::files::Temp;
    use std::fs;
    let temp = Temp::new();
    let open = || Folder::open(&temp.0);
    let dir = open()?;
    let shared = Shared::default();
    let file = temp.0.join("config.txt");
    let c = Config::default();
    for i in 0..2 {
        let key = Key {
            ticks: 133000000000000000 + i,
            width: 50,
            height: 60,
        };
        fs::write(dir.path(key, false), vec![0; 512 * 1024])?;
        fs::write(dir.path(key, true), [1])?;
    }
    let mut next = c.clone();
    next.limits.bytes = 1 << 20;
    let p = plan(&c, &mut next, false, false, &shared, open, |n| n == 1)?.unwrap();
    assert_eq!(p.approved.len(), 1);
    let damaged = Config::parse("history=on\nhistory_max_mb=bad");
    assert!(
        plan(
            &damaged,
            &mut next,
            false,
            false,
            &shared,
            open,
            |_| panic!()
        )
        .is_err()
    );
    let safe = plan(
        &damaged,
        &mut next,
        true,
        false,
        &shared,
        open,
        |_| panic!(),
    )?
    .unwrap();
    assert!(safe.approved.is_empty());
    assert_eq!(next.limits.bytes, 2 << 20);
    next.persist(&file, &damaged, true)?;
    let reloaded = Config::parse(&fs::read_to_string(file)?);
    dir.retain(reloaded.limits, &shared.pinned)?;
    assert_eq!(dir.scan()?.len(), 2);
    Ok(())
}
#[test]
fn policy_matrix_checks_saved_and_restarted_limits() -> Result<()> {
    use crate::history::files::Temp;
    use std::fs;
    for history in ["", "history=on", "history=off", "history=bad"] {
        for items in ["", "history_max_items=5", "history_max_items=bad"] {
            for mb in ["", "history_max_mb=5", "history_max_mb=bad"] {
                let d = Temp::new();
                let file = d.0.join("config.txt");
                let text = format!("# note\n{history}\n{items}\n{mb}\n");
                let old = Config::parse(&text);
                let open = || Folder::open(&d.0);
                let dir = open()?;
                let shared = Shared::default();
                let key = |i: u64| Key {
                    ticks: 133000000000000000 + i,
                    width: 30,
                    height: 20,
                };
                for i in 0..3 {
                    fs::write(dir.path(key(i), false), b"image")?;
                }
                let restart = || -> Result<_> {
                    let c = Config::parse(&fs::read_to_string(&file)?);
                    if c.history && c.retention {
                        dir.retain(c.limits, &shared.pinned)?
                    }
                    Ok(dir.scan()?.len())
                };
                for mut next in [
                    Config::default(),
                    Config {
                        history: true,
                        history_error: false,
                        retention: true,
                        limits: Default::default(),
                        ..old.clone()
                    },
                ] {
                    fs::write(&file, &text)?;
                    plan(&old, &mut next, true, false, &shared, open, |_| panic!())?.unwrap();
                    next.persist(&file, &old, true)?;
                    assert_eq!(restart()?, 3);
                }
                fs::write(&file, &text)?;
                let mut next = old.clone();
                next.history = true;
                next.limits.items = 1;
                let refused = plan(&old, &mut next, false, false, &shared, open, |count| {
                    assert_eq!(count, 2);
                    false
                });
                if !old.retention {
                    assert!(refused.is_err())
                } else {
                    assert!(refused?.is_none())
                }
                assert_eq!(restart()?, 3);
                if old.retention {
                    *shared.pinned.lock().unwrap() = Some(key(0));
                    assert!(
                        plan(&old, &mut next, false, false, &shared, open, |_| panic!()).is_err()
                    );
                    shared.pinned.lock().unwrap().take();
                    let accepted =
                        plan(&old, &mut next, false, false, &shared, open, |n| n == 2)?.unwrap();
                    assert_eq!(accepted.approved.len(), 2);
                    next.persist(&file, &old, false)?;
                    assert_eq!(restart()?, 1);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn settings_history_search_row_shows_toggle_or_one_line_unavailable_reason() {
    let c = Config::default();
    assert!(c.history_search);

    // Available -> switch present with exact required description and ON by default.
    let mut page = Page::new(4);
    draw(
        &mut page,
        &c,
        false,
        LimitReview::None,
        OcrAvailability::Available,
        &crate::policy::Policy::default(),
    );
    assert!(page.items.iter().any(|i| i.action == SearchText));
    assert!(page.has_row(
        "Find captures by their text",
        "The text is read on this computer and stays on this computer.",
    ));

    // NoLanguage / Unavailable:
    // - when setting is ON, switch stays visible so the user can turn OFF and delete saved text.
    // - when setting is OFF, switch is hidden and row shows one-line reason.
    let mut c_off = c.clone();
    c_off.history_search = false;
    for avail in [OcrAvailability::NoLanguage, OcrAvailability::Unavailable] {
        let reason = avail.unavailable_reason().unwrap();
        assert!(!reason.contains('\n'));

        let mut p_on = Page::new(4);
        draw(
            &mut p_on,
            &c,
            false,
            LimitReview::None,
            avail,
            &crate::policy::Policy::default(),
        );
        assert!(
            p_on.items.iter().any(|i| i.action == SearchText),
            "switch must stay visible while ON when {avail:?} so user can delete saved text"
        );
        assert!(p_on.has_row("Find captures by their text", reason));

        let mut p_off = Page::new(4);
        draw(
            &mut p_off,
            &c_off,
            false,
            LimitReview::None,
            avail,
            &crate::policy::Policy::default(),
        );
        assert!(
            !p_off.items.iter().any(|i| i.action == SearchText),
            "switch must be hidden once OFF when {avail:?}"
        );
        assert!(p_off.has_row("Find captures by their text", reason));
    }
}
