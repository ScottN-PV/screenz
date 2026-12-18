//! Source layers come from tools/scroll-corpus/render.py. No desktop input or capture.
use super::*;
use std::fs;
struct Page {
    stride: usize,
    body: Vec<u8>,
    fixed: Vec<u8>,
    footer: bool,
    hover: Vec<u8>,
    pitch: usize,
}
impl Page {
    fn new(name: &str, scale: usize) -> Self {
        let read = |layer: &str| {
            fs::read(format!("../../target/edge-pages/{layer}-{scale}.bgra"))
                .expect("run python tools/scroll-corpus/render.py")
        };
        let body = name.split('-').next().unwrap();
        let stride = 900 * scale / 100 * 4;
        let size = 60 * scale / 100 * stride;
        let fixed = if name.ends_with("-fixed") {
            let i = match body {
                "article" => 0,
                "cards" => 1,
                "table" => 2,
                _ => 3,
            };
            read("fixed")[i * size..(i + 1) * size].to_vec()
        } else {
            vec![]
        };
        Self {
            stride,
            body: read(body),
            fixed,
            footer: body == "chat",
            hover: if name.ends_with("-hover") {
                read(name)
            } else {
                vec![]
            },
            pitch: 36 * scale / 100,
        }
    }
    fn layer(&self, pos: usize, y: usize, len: usize) -> &[u8] {
        let n = self.fixed.len() / self.stride;
        if self.footer && y >= len - n {
            let j = (y + n - len) * self.stride;
            &self.fixed[j..j + self.stride]
        } else if !self.footer && y < n {
            &self.fixed[y * self.stride..(y + 1) * self.stride]
        } else {
            &self.body[(pos + y) * self.stride..(pos + y + 1) * self.stride]
        }
    }
    fn frame(&self, pos: usize, h: usize, pointer: usize, clean: &mut [bool]) -> Bgra8Image {
        let mut f = Bgra8Image::new_zeroed((self.stride / 4) as u32, h as u32).unwrap();
        for (y, row) in f.pixels_mut().chunks_exact_mut(self.stride).enumerate() {
            let j = pos + y;
            if !self.hover.is_empty() && j / self.pitch == (pos + pointer) / self.pitch {
                row.copy_from_slice(&self.hover[j * self.stride..(j + 1) * self.stride]);
            } else {
                clean[j] = true;
                row.copy_from_slice(self.layer(pos, y, h));
            }
        }
        f
    }
}
#[test]
#[ignore = "render local Edge pages first"]
fn edge_pages() {
    let mut faults = 0;
    let mut misses = 0;
    for name in [
        "article",
        "article-fixed",
        "cards-fixed",
        "code",
        "files",
        "log",
        "table",
        "table-fixed",
        "chat",
        "chat-fixed",
        "files-hover",
        "table-hover",
    ] {
        let (mut amber, mut complete, mut wrong, mut bad, mut dirty) = (0, 0, 0, 0, 0);
        for scale in [100, 125] {
            let page = Page::new(name, scale);
            for h in [400usize, 800, 1200] {
                for seed in 0..10usize {
                    let mut clean = vec![false; page.body.len() / page.stride];
                    let pointer = h * (43 + seed % 5 * 3) / 100;
                    let first = page.frame(0, h, pointer, &mut clean);
                    let mut s = Stitcher::with_dpi(&first, (scale * 96 / 100) as u32).unwrap();
                    let cursor = (!page.hover.is_empty()).then_some(pointer as i32);
                    s = s.with_pointer(cursor);
                    let mut rng = (seed + 1) * 707 + h + scale;
                    let mut pos = 0usize;
                    let mut valid = true;
                    let mut last = false;
                    for step in 0..12 {
                        rng = (rng * 48271) % 2147483647;
                        let d = if seed % 2 == 0 {
                            5 + rng % 56
                        } else {
                            100 + rng % (h.min(600) / 2 - 99)
                        };
                        pos = if seed % 3 != 0 && (5..7).contains(&step) {
                            pos.saturating_sub(d)
                        } else {
                            pos + d
                        };
                        let mut next = clean.clone();
                        let f = page.frame(pos, h, pointer, &mut next);
                        let state = s.push_at(&f, cursor);
                        last = matches!(state, State::Good | State::Blank(_));
                        if !last && !s.at_reference_at(&f, cursor) {
                            if amber < 3 {
                                println!(
                                    "lost {name} {scale} {h} {seed} step {step} pos {pos} prior {} cursor {pointer} bands {:?}",
                                    s.position(),
                                    s.fixed
                                );
                            }
                            amber += 1;
                        }
                        let found = match state {
                            State::Good => Some(s.position()),
                            State::Blank(p) => Some(p),
                            _ => None,
                        };
                        if found.is_some_and(|p| p != pos as i32) {
                            wrong += 1;
                            valid = false;
                        }
                        if state == State::Good {
                            clean = next;
                        }
                        if valid {
                            for (y, &seen) in clean.iter().enumerate().take(s.height()) {
                                let row = s.assembled().row(y as u32);
                                if row == page.layer(0, y, s.height()) {
                                    continue;
                                }
                                if !page.hover.is_empty()
                                    && row == &page.hover[y * page.stride..(y + 1) * page.stride]
                                {
                                    if seen {
                                        if dirty < 3 {
                                            println!(
                                                "dirty {name} {scale} {h} {seed} step {step} pos {pos} y {y} cursor {pointer}"
                                            );
                                        }
                                        dirty += 1;
                                        valid = false;
                                        break;
                                    }
                                    continue;
                                }
                                if bad < 2 {
                                    println!(
                                        "bad {name} {scale} {h} {seed} step {step} pos {pos} y {y} bands {:?}",
                                        s.fixed
                                    );
                                }
                                bad += 1;
                                valid = false;
                                break;
                            }
                        }
                    }
                    complete += usize::from(valid && last);
                }
            }
        }
        println!(
            "{name} amber={amber}/720 complete={complete}/60 wrong={wrong} bad={bad} dirty={dirty}"
        );
        faults += wrong + bad + dirty;
        misses += usize::from(complete < 59 || amber > 14);
    }
    assert_eq!(faults, 0);
    assert_eq!(misses, 0, "normal-use targets");
}
