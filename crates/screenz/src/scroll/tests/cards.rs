//! Reuse the manual card corpus. Only the simulated input knows the wheel rate.
use super::super::auto::{Input, Method, NOTCH};
use super::*;
use std::cell::Cell;

struct Sim<'a>(&'a Cell<i32>);
impl Input for Sim<'_> {
    fn check(&self) -> std::result::Result<(), Pause> {
        Ok(())
    }
    fn send(&mut self, method: Method, units: i32) -> std::result::Result<bool, Pause> {
        assert_eq!(method, Method::Posted);
        assert_eq!(self.0.replace(units), 0);
        Ok(true)
    }
}
#[derive(PartialEq, Debug)]
enum Outcome {
    Complete,
    Paused,
    Wrong,
}
fn capture(page: &[u8], dpi: u32, h: i32, rate: i32) -> Outcome {
    let w = 800 * dpi / 96;
    let stride = w as usize * 4;
    let total = page.len() / stride;
    assert_eq!(total, 11000);
    let end = total as i32 - h;
    let frame = |pos: i32| {
        Bgra8Image::from_vec(
            w,
            h as u32,
            w * 4,
            page[pos as usize * stride..(pos + h) as usize * stride].to_vec(),
        )
        .unwrap()
    };
    let command = Cell::new(0);
    let mut run = Run::new(Sim(&command), 60);
    let mut stitch = Stitcher::with_dpi(&frame(0), dpi).unwrap();
    let mut pos = 0;
    let mut now = Duration::ZERO;
    let mut changed = false;
    loop {
        let mut action = run.tick(now, changed, false, false);
        if let Action::Join(predicted) = action {
            let f = frame(pos);
            let old = stitch.position();
            let state = if run.forward_request() {
                stitch.push_forward(&f, predicted, now)
            } else {
                stitch.push_timed(&f, None, None, now)
            };
            if (state == State::Good
                && (stitch.position() != pos || stitch.height() < (pos + h) as usize))
                || matches!(state, State::Blank(at) if at != pos)
            {
                eprintln!(
                    "wrong dpi={dpi} h={h} rate={rate} pos={pos} accepted={}",
                    stitch.position()
                );
                return Outcome::Wrong;
            }
            let sample = observation(
                state,
                stitch.position() - old,
                state != State::Good && !stitch.at_reference(&f),
            );
            action = run.observe(sample, stitch.body_height());
        }
        match action {
            Action::Publish => {
                if pos != end || stitch.height() != total {
                    return Outcome::Paused;
                }
                if !page
                    .chunks_exact(stride)
                    .enumerate()
                    .all(|(y, row)| stitch.assembled().row(y as u32) == row)
                {
                    eprintln!(
                        "wrong dpi={dpi} h={h} rate={rate} pos={pos} accepted={}",
                        stitch.position()
                    );
                    return Outcome::Wrong;
                }
                return Outcome::Complete;
            }
            Action::Pause(reason) => {
                eprintln!(
                    "pause {reason:?} dpi={dpi} h={h} rate={rate} pos={pos} accepted={} {:?}",
                    stitch.position(),
                    stitch.rejection()
                );
                return Outcome::Paused;
            }
            _ => (),
        }
        let units = command.replace(0);
        let next = (pos + units * rate / NOTCH).clamp(0, end);
        changed = next != pos;
        pos = next;
        now += Duration::from_millis(if changed {
            17
        } else if units != 0 {
            301
        } else {
            40
        });
    }
}

#[test]
#[ignore = "render the card fixtures with crates/screenz-stitch/tests/render-cards.ps1"]
fn auto_card_pages() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cards");
    let mut passed = true;
    for name in ["members", "survey", "orders", "badge", "sheet"] {
        let mut complete = 0;
        let mut wrong = 0;
        let mut sessions = 0;
        for (scale, dpi) in [("1", 96), ("1.5", 144), ("2", 192)] {
            let page = fs::read(dir.join(format!("doc-{name}-{scale}.bin"))).unwrap();
            for height in [420, 520, 640, 760] {
                let h = (height * dpi as i32 / 96).min(1400);
                for rate in [45, 72, 96, 120] {
                    sessions += 1;
                    match capture(&page, dpi, h, rate * dpi as i32 / 96) {
                        Outcome::Complete => complete += 1,
                        Outcome::Wrong => wrong += 1,
                        Outcome::Paused => (),
                    }
                }
            }
        }
        println!("{name} complete={complete}/{sessions} wrong={wrong}");
        passed &= wrong == 0 && complete == sessions;
    }
    assert!(passed);
}
