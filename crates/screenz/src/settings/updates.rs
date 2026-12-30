use super::*;

fn wrap_plain(text: &str, max_cols: usize, max_lines: usize) -> String {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut line = String::new();
        let mut len = 0;
        for word in raw.split_whitespace() {
            let mut rest = word;
            while !rest.is_empty() {
                let take = rest.chars().count().min(max_cols);
                if len > 0 && len + 1 + take > max_cols {
                    out.push(std::mem::take(&mut line));
                    len = 0;
                    if out.len() >= max_lines {
                        return out.join("\n");
                    }
                }
                let cut = rest.char_indices().nth(take).map_or(rest.len(), |(i, _)| i);
                if len > 0 {
                    line.push(' ');
                    len += 1;
                }
                line.push_str(&rest[..cut]);
                len += take;
                rest = &rest[cut..];
                if !rest.is_empty() {
                    out.push(std::mem::take(&mut line));
                    len = 0;
                    if out.len() >= max_lines {
                        return out.join("\n");
                    }
                }
            }
        }
        if !line.is_empty() || raw.is_empty() && !out.is_empty() {
            out.push(line);
            if out.len() >= max_lines {
                return out.join("\n");
            }
        }
    }
    out.join("\n")
}

pub fn draw(p: &mut Page, c: &Config, policy: &crate::policy::Policy) {
    let locked = policy.disable_update_check;
    let s = crate::update::status();
    p.subtitle = if locked {
        crate::policy::UPDATES_MANAGED_MESSAGE
    } else {
        "Screenz checks in the background. You choose when to install."
    };
    let time = if s.last.is_empty() { "Never" } else { &s.last };
    let controls_start = p.items.len();
    p.row(
        concat!("Installed version   ", env!("CARGO_PKG_VERSION")),
        &format!("Last check   {time}"),
        74,
        None,
    );
    p.button(Check, "Check now", 110);
    p.row(
        "Check for updates automatically",
        "Check after startup and every six hours.",
        76,
        Some((AutoCheck, !locked && c.updates)),
    );
    if locked {
        p.lock_from(controls_start);
    } else if !s.notes.is_empty() {
        let wrapped = wrap_plain(&s.notes, 70, 8);
        let lines = wrapped.lines().count().max(1) as i32;
        p.row("What is new", &wrapped, (48 + lines * 18).min(194), None);
    }
}
