use super::*;
use crate::history::codec::{Codec, Format};
use crate::library::{layout::Area, paint::Surface};
use hud::Plane;
use std::{fs, path::Path};
use windows::Win32::Graphics::Gdi::{DT_LEFT, GdiFlush};

#[test]
fn repeat_trigger_pauses_auto_and_finishes_manual() {
    let mut trigger = TriggerGuard::default();
    let now = Instant::now();
    assert_eq!(trigger.trigger(true), Choice::Stop);
    assert_eq!(trigger.trigger(false), Choice::Done);
    for held in [false, true] {
        trigger.pause(now);
        trigger.refresh(
            now + Duration::from_millis(if held { 1200 } else { 200 }),
            held,
        );
        assert_eq!(trigger.trigger(false), Choice::Stop);
        assert_eq!(trigger.trigger(false), Choice::Done);
    }
    trigger.pause(now);
    trigger.refresh(now + Duration::from_secs(1), false);
    assert_eq!(trigger.trigger(false), Choice::Done);
}

#[test]
fn auto_and_manual_result_keep_the_pill_for_late_clicks() {
    assert_eq!(
        result_duration(Some(Status::Finished), true),
        Duration::from_millis(700)
    );
    assert_eq!(result_duration(None, true), Duration::from_millis(700));
    assert_eq!(
        outcome(None, true, SaveState::Saved),
        Status::Result("Done", "Copied and saved")
    );
    assert_eq!(
        result_duration(Some(Status::Limit), true),
        Duration::from_millis(1600)
    );
    assert_eq!(
        result_duration(Some(Status::Finished), false),
        Duration::from_millis(1600)
    );
    assert_eq!(
        outcome(Some(Status::Finished), true, SaveState::Saved),
        Status::Result("End of page", "Copied and saved")
    );
}

#[test]
fn automatic_stop_preserves_the_current_capture() {
    assert_eq!(automatic(false, IDLE - Duration::from_millis(1)), None);
    assert_eq!(automatic(false, IDLE), Some(Status::Timeout));
    assert_eq!(automatic(true, Duration::ZERO), Some(Status::Limit));
}

#[test]
#[ignore = "offscreen scroll controls"]
fn render_scroll_controls() -> Result<()> {
    draw_controls(
        "scroll",
        &[
            ("good", 2840, Status::Tracking),
            ("amber", 4810, Status::Lost),
            ("limit", 60000, Status::Limit),
        ],
    )
}

#[test]
#[ignore = "offscreen pill states at 125 percent"]
fn render_auto_controls() -> Result<()> {
    draw_controls(
        "auto",
        &[
            ("ready", 2840, Status::Tracking),
            ("shortcuts", 2840, Status::Tracking),
            ("running", 4810, Status::Auto),
            ("retry", 5210, Status::Retrying),
            ("paused", 5400, Status::Paused(Pause::Manual)),
            ("elevated", 784, Status::Paused(Pause::Elevated)),
            ("target", 8704, Status::Paused(Pause::Target)),
            ("unavailable", 900, Status::Paused(Pause::Unavailable)),
            ("lost", 5703, Status::Paused(Pause::Lost)),
            ("step-limit", 28040, Status::Paused(Pause::Limit)),
            ("amber", 4020, Status::Lost),
            ("limit", 60000, Status::Limit),
            ("timeout", 4780, Status::Timeout),
            (
                "finished",
                10000,
                outcome(Some(Status::Finished), true, SaveState::Saved),
            ),
            (
                "result",
                60000,
                Status::Result("Capture limit reached", "Copied and saved"),
            ),
        ],
    )
}

fn draw_controls(prefix: &str, states: &[(&str, usize, Status)]) -> Result<()> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    fs::create_dir_all(&dir)?;
    let layout = Layout::new(Rect::new(52, 38, 596, 236), Rect::new(0, 0, 700, 384), 120);
    let codec = Codec::new()?;
    for &(name, height, status) in states {
        let layout = Layout {
            pass: name == "shortcuts",
            ..layout
        };
        let mut s = Surface::new(700, 384)?;
        s.fill(Area::new(0, 0, 700, 384), 0xe6edf3, 0);
        s.fill(Area::new(52, 38, 596, 236), 0xffffff, 0);
        s.text(
            Area::new(86, 57, 400, 26),
            "FIELD NOTES     /     03",
            15,
            0x287174,
            650,
            DT_LEFT,
        );
        s.text(
            Area::new(86, 88, 490, 40),
            "A walk along the coast",
            29,
            0x102639,
            650,
            DT_LEFT,
        );
        for (i, t) in [
            "The morning tide left a ribbon of sand along the rocks.",
            "At the last turn, the path opened onto a quiet cove.",
            "We stopped to watch the gulls drift over the water.",
        ]
        .into_iter()
        .enumerate()
        {
            s.text(
                Area::new(86, 139 + i as i32 * 30, 530, 28),
                t,
                18,
                0x42566b,
                400,
                DT_LEFT,
            );
        }
        for a in layout.bars {
            s.fill(a, hud::TEAL, 0);
        }
        layout.paint(&mut s, layout.pill.x, layout.pill.y, height, status);
        fs::write(
            dir.join(format!("{prefix}-{name}.png")),
            codec.encode(&s.pixels(), Format::Png, false)?,
        )?;
    }
    Ok(())
}

pub(super) fn synthetic(w: u32, h: u32) -> Bgra8Image {
    let mut doc = Bgra8Image::new_zeroed(w, h).unwrap();
    for (y, row) in doc
        .pixels_mut()
        .chunks_exact_mut(w as usize * 4)
        .enumerate()
    {
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let n = y as u32;
            let seed = n.wrapping_mul(0x849135).rotate_left((x % 19) as u32);
            let base = if (25..65).contains(&(x % 180)) && y % 64 < 40 {
                90
            } else {
                46
            };
            px.copy_from_slice(&[
                base + 25 + (seed % 37) as u8,
                base + ((seed >> 9) % 19) as u8,
                base - 25 + ((seed >> 19) % 25) as u8,
                255,
            ]);
        }
    }
    doc
}
fn same_rgb(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0.iter())
            .all(|(a, b)| a[..3] == b[..3])
}
#[test]
#[ignore = "brief nonactivating synthetic window, Desktop Duplication only"]
fn scroll_gpu() -> Result<()> {
    enable_per_monitor_dpi_v2()?;
    let mut app = App::new(QpcClock::new()?, true)?;
    assert!(
        app.pump
            .run_until(&mut app.engine, Duration::from_secs(6), |e| {
                e.all_displays_ready()
            })?
    );
    app.prepare(false)?;
    let display = app
        .engine
        .displays()
        .into_iter()
        .find(|d| d.is_primary)
        .unwrap();
    let (w, h) = (480, 300);
    let rect = Rect::new(80, 100, w, h);
    let desktop = Rect::new(display.bounds.x + rect.x, display.bounds.y + rect.y, w, h);
    let area = Area::new(desktop.x, desktop.y, w as i32, h as i32);
    let doc = synthetic(w, 3200);
    let sheet = Surface::new(w as i32, 3200)?;
    sheet.image(Area::new(0, 0, w as i32, 3200), &doc);
    unsafe {
        GdiFlush().ok()?;
    }
    let window = Plane::new(area, true, false)?;
    window.paint(&sheet, 0)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let first = loop {
        assert!(
            Instant::now() < deadline,
            "synthetic document was not visible"
        );
        app.pump
            .run_for(&mut app.engine, Duration::from_millis(20))?;
        let id = app.engine.trigger_desktop(&display.device_name)?;
        let overlay = app.overlays[0].id;
        app.engine.hide_overlay(overlay)?;
        let img = app.scroll_start(id, overlay, rect)?;
        app.engine.end_capture(id)?;
        if same_rgb(img.pixels(), &doc.pixels()[..img.pixels().len()]) {
            break img;
        }
    };
    app.retire();
    assert!(app.overlays.is_empty());
    let mut stream = app.engine.stream_region(&display.device_name, rect)?;
    let pump = &mut app.pump;
    let mut hud = Hud::new(Layout::new(desktop, display.bounds, 120), h as usize)?;
    let mut results = Vec::new();
    for (step, count) in [(4, 12), (64, 10), (282, 8), (283, 1)] {
        let mut stitch = Stitcher::new(&first).unwrap();
        let mut last_state = State::Waiting;

        let clock = Instant::now();
        for i in 1..=count {
            let y = step * i;
            window.paint(&sheet, y)?;
            let start = Instant::now();
            let target = &doc.pixels()
                [y as usize * w as usize * 4..(y as usize + h as usize) * w as usize * 4];
            loop {
                if start.elapsed() > Duration::from_secs(1) {
                    return Err(format!(
                        "synthetic frame mismatch or timeout at step {step} frame {i}"
                    )
                    .into());
                }
                if let Some(frame) = stream.poll()?
                    && same_rgb(frame.pixels(), target)
                {
                    last_state = stitch.push(frame);
                    hud.update(
                        stitch.height(),
                        if last_state == State::Lost {
                            Status::Lost
                        } else {
                            Status::Tracking
                        },
                    )?;
                    break;
                }
                if stream.step(pump, Duration::from_micros(500))? == PumpStatus::Quit {
                    return Err("probe interrupted".into());
                }
            }
        }
        let elapsed = clock.elapsed().as_secs_f64();
        let image = stitch.finish();
        let expected = if step == 283 {
            assert_eq!(last_state, State::Lost);
            h
        } else {
            h + (step * count) as u32
        };
        assert_eq!(image.height(), expected);
        assert!(
            same_rgb(image.pixels(), &doc.pixels()[..image.pixels().len()]),
            "wrong join"
        );
        println!(
            "step={step} count={count} height={expected} rate={:.0} px/s state={last_state:?}",
            f64::from(step * count) / elapsed
        );
        results.push((step, image));
    }
    drop(hud);
    drop(window);
    let restart = Instant::now();
    drop(stream);
    assert!(
        pump.run_until(&mut app.engine, Duration::from_secs(6), |e| {
            e.all_displays_ready()
        })?
    );
    let seeded = restart.elapsed();
    app.prepare(false)?;
    println!(
        "reseed_ms={:.3} ready_including_overlays_ms={:.3}",
        seeded.as_secs_f64() * 1000.,
        restart.elapsed().as_secs_f64() * 1000.
    );
    let codec = Codec::new()?;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    for (step, image) in results {
        fs::write(
            dir.join(format!("scroll-test-{step}.png")),
            codec.encode(&image, Format::Png, false)?,
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "large synthetic scroll memory measurement, run one height per process"]
fn measure_scroll_memory() -> Result<()> {
    use crate::history::files::{Folder, Key, Temp};
    use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    let memory = |label: &str| {
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut c,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
            .unwrap()
        };
        println!(
            "{label} resident={:.2} peak={:.2} MiB",
            c.WorkingSetSize as f64 / 1048576.,
            c.PeakWorkingSetSize as f64 / 1048576.
        );
    };
    let height = match std::env::var("SCREENZ_TEST_HEIGHT").as_deref() {
        Ok("60000") => 60000,
        _ => 20000,
    };
    let key = Key {
        ticks: 133000000000000000,
        width: 1600,
        height,
    };
    let tmp = Temp::new();
    let folder = Folder::open(&tmp.0)?;
    let codec = Codec::new()?;
    let frame = |pos: u32| {
        let mut image = Bgra8Image::new_zeroed(1600, 1200).unwrap();
        for (i, row) in image
            .pixels_mut()
            .as_chunks_mut::<6400>()
            .0
            .iter_mut()
            .enumerate()
        {
            let y = pos + i as u32;
            row.as_chunks_mut::<4>()
                .0
                .fill([y as u8, (y >> 8) as u8, 200, 255]);
            row[2048..2560].fill(63);
        }
        image
    };
    memory("initial");
    let mut stitch = Stitcher::new(&frame(0)).unwrap();
    for pos in (400..=height - 1200).step_by(400) {
        assert_eq!(stitch.push(&frame(pos)), State::Good);
    }
    assert_eq!(stitch.height(), height as usize);
    memory("blocks");
    let now = Instant::now();
    let image = stitch.into_rows();
    let dib = Publication::from_scroll(&image)?;
    println!(
        "height={height} done_to_dib_ms={:.3}",
        now.elapsed().as_secs_f64() * 1000.
    );
    memory("dib");
    drop(dib);
    folder.save_scroll(key, image, &codec, u64::MAX)?;
    memory("settled");
    assert_eq!(folder.scan()?, [key]);
    Ok(())
}

#[test]
#[ignore = "offscreen GDI text paths"]
fn text_paths() -> Result<()> {
    use windows::{Win32::Graphics::Gdi::*, core::w};
    let mut all_errors = 0;
    for kind in ["files", "log", "code", "numbered", "prose", "table", "chat"] {
        for h in [400u32, 800, 1300] {
            let mut totals = [0; 2];
            let mut errors = 0;
            let mut premature = 0;
            let mut jumps = 0;
            for (wi, w) in [900u32, 1600].into_iter().enumerate() {
                for quality in [ANTIALIASED_QUALITY, CLEARTYPE_QUALITY] {
                    let surface = Surface::new(w as i32, 4800)?;
                    surface.fill(Area::new(0, 0, w as i32, 4800), 0xffffff, 0);
                    unsafe {
                        let font = CreateFontW(
                            -16,
                            0,
                            0,
                            0,
                            400,
                            0,
                            0,
                            0,
                            DEFAULT_CHARSET,
                            OUT_DEFAULT_PRECIS,
                            CLIP_DEFAULT_PRECIS,
                            quality,
                            DEFAULT_PITCH.0 as u32,
                            if matches!(kind, "log" | "code" | "numbered") {
                                w!("Consolas")
                            } else {
                                w!("Segoe UI")
                            },
                        );
                        assert!(!font.is_invalid());
                        let old = SelectObject(surface.dc, font.into());
                        for i in 0..176 {
                            let code = [
                                "fn load_image(path: &Path) -> Result<Image> {",
                                "    let file = File::open(path)?;",
                                "    let bytes = read_header(file)?;",
                                "    Ok(Image::decode(bytes)?)",
                                "}",
                                "",
                                "    // Load the next image",
                            ];
                            let t = match kind {
                                "files" => format!(
                                    "IMG_{}.jpg                        JPEG image                2026-12-15                141 KB",
                                    1000 + i
                                ),
                                "log" => format!(
                                    "08:{:02}:{:02}.000   INFO [jobs] Successfully processed queued message",
                                    i / 60,
                                    i % 60
                                ),
                                "code" | "numbered" => format!(
                                    "{}{}",
                                    if kind == "numbered" {
                                        format!("{i:03}   ")
                                    } else {
                                        String::new()
                                    },
                                    if i % 7 == 0 {
                                        format!(
                                            "fn load_image_{i}(path: &Path) -> Result<Image> {{"
                                        )
                                    } else {
                                        code[i % 7].to_owned()
                                    }
                                ),
                                "prose" => format!(
                                    "{} The {} {} near the {}. A walk along the coast took us past the rocks at low tide.",
                                    ["Today", "Earlier", "At dusk", "At dawn"][i % 4],
                                    ["tide", "wind", "wave", "surf", "rain"][i % 5],
                                    [
                                        "rose", "fell", "returned", "changed", "stopped",
                                        "started", "turned"
                                    ][i % 7],
                                    ["sand", "cove", "cliffs", "path", "footbridge", "village"]
                                        [i % 6]
                                ),
                                "table" => format!(
                                    "{:02}           Invoice paid                      Same quantity                    Complete",
                                    i % 100
                                ),
                                _ => format!(
                                    "{}     The meeting starts at {:02}:{:02}. Please bring the notes.",
                                    ["Fran", "Kai", "Asha", "Alice"][i % 4],
                                    8 + i / 60,
                                    i % 60
                                ),
                            };
                            TextOutW(
                                surface.dc,
                                if kind == "table" { 1 } else { 38 },
                                i as i32 * 27 + 4,
                                &t.encode_utf16().collect::<Vec<_>>(),
                            )
                            .ok()?;
                        }
                        SelectObject(surface.dc, old);
                        let _ = DeleteObject(font.into());
                    }
                    let doc = surface.pixels();
                    let get = |y: u32| doc.crop(Rect::new(0, y as i32, w, h)).unwrap();
                    for path in 0..6u32 {
                        let mut seed = path + u32::from(quality.0) * 13;
                        let mut stitch = Stitcher::new(&get(0)).unwrap();
                        let mut pos = 0;
                        let mut complete = true;
                        for i in 0..9 {
                            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                            let step = if path == 0 { 100 } else { 100 + seed % 201 };
                            if i == 0 {
                                jumps += 1;
                                if stitch.push(&get(pos + h * 97 / 100)) == State::Good {
                                    premature += 1;
                                    errors += 1;
                                    break;
                                }
                                stitch.push(&get(pos));
                            }
                            pos += step;
                            if stitch.push(&get(pos)) != State::Good {
                                complete = false;
                                break;
                            }
                            if stitch.height() != (h + pos) as usize {
                                errors += 1;
                                complete = false;
                                break;
                            }
                        }
                        let rows = stitch.into_rows();
                        if !(0..rows.height() as u32).all(|y| rows.row(y) == doc.row(y)) {
                            errors += 1;
                            complete = false;
                        }
                        totals[wi] += usize::from(complete);
                    }
                }
            }
            println!(
                "{kind} {h}: complete={totals:?} errors={errors} jumps={jumps} accepted={premature}"
            );
            assert_eq!(jumps, 24);
            all_errors += errors;
        }
    }
    assert_eq!(all_errors, 0);
    Ok(())
}

#[test]
fn waiting_away_from_reference_turns_amber_without_extending_deadline() {
    let first = Bgra8Image::new_zeroed(100, 400).unwrap();
    let mut stitch = Stitcher::new(&first).unwrap();
    let another = synthetic(100, 400);
    assert_eq!(stitch.push(&another), State::Waiting);
    assert_eq!(
        progress(
            Status::Tracking,
            false,
            stitch.at_reference(&another),
            false
        ),
        (Status::Lost, false)
    );
    assert_eq!(
        progress(Status::Lost, false, stitch.at_reference(&first), false),
        (Status::Tracking, true)
    );
    assert_eq!(
        progress(Status::Tracking, false, true, false),
        (Status::Tracking, false)
    );
    assert_eq!(
        progress(Status::Tracking, true, false, true),
        (Status::Tracking, true)
    );
    assert_eq!(
        progress(Status::Lost, false, false, false),
        (Status::Lost, false)
    );
}
#[test]
fn clipboard_failure_preserves_history_and_reports_the_real_result() {
    let mut h = history::History::default();
    let mut r = keep_interrupted(
        &mut h,
        Stitcher::new(&synthetic(160, 100)).unwrap(),
        &"device loss",
    );
    assert_eq!(r.state(), SaveState::Off);
    assert_eq!(
        outcome(None, false, SaveState::Saved),
        Status::Result("Clipboard failed", "Saved in history")
    );
    assert_eq!(
        outcome(Some(Status::Limit), true, SaveState::Failed),
        Status::Result("Capture limit reached", "Copied - save failed")
    );
    assert_eq!(
        outcome(Some(Status::Timeout), true, SaveState::Queued),
        Status::Result("No progress for 120 s", "Copied - queued")
    );
}

mod pages;
fn audit_pages(seeds: &[u32]) -> Result<()> {
    let mut failures = 0;
    for group in pages::GROUPS {
        let (mut wrong, mut bad_rows, mut lost, mut complete, mut frames) = (0, 0, 0, 0, 0);
        for &seed in seeds {
            let page = pages::Page::make(group, seed)?;
            let mut s = Stitcher::new(&page.view(0)).unwrap();
            let mut foot = 0;
            let mut high = 0;
            let mut correct = true;
            let mut last = false;
            for (i, &pos) in page.positions.iter().enumerate().skip(1) {
                let f = page.view(i);
                let state = s.push(&f);
                frames += 1;
                last = state == State::Good;
                if !last && !matches!(state, State::Blank(_)) && !s.at_reference(&f) {
                    lost += 1;
                }
                let accepted = match state {
                    State::Good => Some(s.position()),
                    State::Blank(y) => Some(y),
                    _ => None,
                };
                if accepted.is_some_and(|y| y != pos as i32) {
                    if wrong < 2 {
                        println!(
                            "position {group} {seed} step {i} expected {pos} got {}",
                            s.position()
                        );
                    }
                    wrong += 1;
                    correct = false;
                }
                if last && pos > high {
                    high = pos;
                    foot = page.footer(i);
                }
                let len = s.height() as u32;
                if let Some(y) = (0..len).find(|&y| !page.valid(y, s.assembled().row(y), len, foot))
                    && correct
                {
                    if bad_rows < 2 {
                        println!("row {group} {seed} step {i} at {y} height {len} foot {foot}");
                    }
                    bad_rows += 1;
                    correct = false;
                }
            }
            complete += usize::from(
                correct && last && s.position() == *page.positions.last().unwrap() as i32,
            );
        }
        println!(
            "{group} sessions={} wrong={wrong} false_rows={bad_rows} lost={lost}/{frames} ({:.2}%) completed={complete}",
            seeds.len(),
            lost as f64 * 100. / frames as f64
        );
        failures += wrong + bad_rows;
    }
    assert_eq!(failures, 0);
    Ok(())
}
#[test]
fn small_page_oracle() -> Result<()> {
    audit_pages(&[0, 4, 2, 8, 17, 38, 45, 60, 63, 172, 185, 205, 220])
}
#[test]
#[ignore = "2048 independent offscreen GDI sessions"]
fn full_page_oracle() -> Result<()> {
    audit_pages(&(0..256).collect::<Vec<_>>())
}

#[test]
fn only_a_pointer_inside_the_box_has_a_row() {
    let rect = Rect::new(-200, 50, 140, 320);
    for p in [
        None,
        Some((-201, 50)),
        Some((-60, 50)),
        Some((-140, 49)),
        Some((-140, 370)),
    ] {
        assert_eq!(pointer_row(rect, p), None);
    }
    assert_eq!(pointer_row(rect, Some((-200, 369))), Some(319));
}

mod live;

#[test]
fn repeated_code_after_loss() -> Result<()> {
    let page = pages::Page::make("code", 205)?;
    let mut s = Stitcher::new(&page.view(0)).unwrap();
    for (i, &pos) in page.positions.iter().enumerate().skip(1) {
        if s.push(&page.view(i)) == State::Good {
            assert_eq!(s.position(), pos as i32);
        }
    }
    Ok(())
}
#[test]
fn scroll_session_finishes_widget_opening_and_closing() -> Result<()> {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::{
            Controls::WM_MOUSELEAVE,
            WindowsAndMessaging::{SendMessageW, WM_MOUSEMOVE},
        },
    };
    let mut tab = crate::tab::Tab::new(screenz_win::QpcClock::new()?, Default::default(), true)?;
    let (cx, cy) = tab.prep_cloaked_rest_for_test()?;
    assert_eq!(tab.progress_for_test(), 0.0);

    // First WM_MOUSEMOVE opens the widget synchronously to frame 1 (~55%).
    let lp = LPARAM(((cy as u16 as isize) << 16) | (cx as u16 as isize));
    unsafe {
        SendMessageW(tab.hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(lp));
    }
    let p1 = tab.progress_for_test();
    assert!(
        (0.5..1.0).contains(&p1),
        "expected partial frame 1, got {p1}"
    );

    // Drive events through the exact scroll session motion filter until fully open (1.0).
    let open_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < open_deadline && tab.progress_for_test() < 1.0 {
        while let Some(ev) = tab.poll() {
            if is_session_widget_event(&ev) {
                let _ = tab.handle(ev)?;
            }
        }
        tab.tick()?;
        std::thread::sleep(tab.motion_wait(Duration::from_millis(5)));
    }
    assert_eq!(
        tab.progress_for_test(),
        1.0,
        "widget stuck partly open during scroll"
    );

    // Pointer leaves -> must close cleanly back to rest (0.0) without sticking open.
    unsafe {
        SendMessageW(tab.hwnd, WM_MOUSELEAVE, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    let close_deadline = Instant::now() + Duration::from_millis(900);
    while Instant::now() < close_deadline && tab.progress_for_test() > 0.0 {
        while let Some(ev) = tab.poll() {
            if is_session_widget_event(&ev) {
                let _ = tab.handle(ev)?;
            }
        }
        tab.tick()?;
        std::thread::sleep(tab.motion_wait(Duration::from_millis(10)));
    }
    assert_eq!(
        tab.progress_for_test(),
        0.0,
        "widget did not close back to rest"
    );
    Ok(())
}
mod cards;
