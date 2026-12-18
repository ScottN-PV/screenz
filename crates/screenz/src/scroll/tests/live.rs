use super::*;

fn freeze(app: &mut App, index: usize, rect: Rect) -> Result<Bgra8Image> {
    let id = app.engine.trigger_desktop(&app.tab.screens[0].name)?;
    let overlay = app.overlays[index].id;
    let start = Instant::now();
    while !app
        .engine
        .stage_overlay(overlay, id, &OverlayScene::default())?
    {
        assert!(start.elapsed() < Duration::from_secs(1));
        app.pump.step(&mut app.engine, Duration::from_millis(1))?;
    }
    app.engine.advance_selection(id, overlay)?;
    app.engine.hide_overlay(overlay)?;
    let img = app.scroll_start(id, overlay, rect)?;
    app.engine.end_capture(id)?;
    Ok(img)
}

fn ready(app: &mut App) -> Result<()> {
    assert!(
        app.pump
            .run_until(&mut app.engine, Duration::from_secs(5), |e| e
                .all_displays_ready())?
    );
    app.prepare(false)
}

#[test]
#[ignore = "brief nonactivating ClearType windows on each display, real desktop duplication"]
fn live_panes() -> Result<()> {
    enable_per_monitor_dpi_v2()?;
    let mut app = App::new(QpcClock::new()?, true)?;
    let (w, h) = (1067, 598);
    let mut failures = 0;
    ready(&mut app)?;
    let count = app.tab.screens.len();
    assert!(count > 0);
    let control = std::env::var_os("SCREENZ_CONTROL").is_some();
    for side in [0, 250].into_iter().filter(|s| control || *s > 0) {
        for index in 0..count {
            if app.overlays.is_empty() {
                ready(&mut app)?;
            }
            let screen = &app.tab.screens[index];
            let (name, b, dpi) = (screen.name.clone(), screen.bounds, screen.dpi);
            let rect = Rect::new(113, 137, w, h);
            let desktop = Rect::new(b.x + rect.x, b.y + rect.y, w, h);
            let mut sheet = Surface::new(w as i32, 1000)?;
            sheet.fill(Area::new(0, 0, w as i32, 1000), 0xfdfdfd, 0);
            for i in 0..36 {
                sheet.text(Area::new(side+12,i*28,w as i32-side-22,28),&format!("Record {:04}    Measurement {:08}    Sample {:08}   Progress report from December",i+2021,i*17349,i*93473),19,0x263852,400,DT_LEFT);
            }
            let mut nav = Surface::new(250, h as i32)?;
            nav.fill(Area::new(0, 0, 250, h as i32), 0xe1e6ec, 0);
            for i in 0..20 {
                nav.text(
                    Area::new(12, i * 30, 226, 30),
                    &format!("Section {:03}  /  {:07}", i, i * 1357),
                    18,
                    0x253951,
                    500,
                    DT_LEFT,
                );
            }
            let source = sheet.pixels();
            let window = Plane::new(
                Area::new(desktop.x, desktop.y, w as i32, h as i32),
                true,
                false,
            )?;
            let panel = if side > 0 {
                Some(Plane::new(
                    Area::new(desktop.x, desktop.y, side, h as i32),
                    true,
                    false,
                )?)
            } else {
                None
            };
            let deadline = Instant::now() + Duration::from_secs(15);
            let steps = [0, 10, 38, 91, 174, 294];
            let mut frozen = Vec::new();
            for y in steps {
                window.paint(&sheet, y)?;
                if let Some(p) = &panel {
                    p.paint(&nav, 0)?;
                }
                let start = Instant::now();
                loop {
                    assert!(
                        start.elapsed() < Duration::from_secs(1) && Instant::now() < deadline,
                        "test page not visible"
                    );
                    app.pump
                        .run_for(&mut app.engine, Duration::from_millis(32))?;
                    let img = freeze(&mut app, index, rect)?;
                    if (0..h).all(|r| {
                        same_rgb(
                            &img.row(r)[side as usize * 4..],
                            &source.row(r + y as u32)[side as usize * 4..],
                        )
                    }) {
                        frozen.push(img);
                        break;
                    }
                }
            }
            window.paint(&sheet, 0)?;
            app.pump
                .run_for(&mut app.engine, Duration::from_millis(70))?;
            let first = freeze(&mut app, index, rect)?;
            assert!(first.pixels() == frozen[0].pixels());
            app.retire();
            let mut stream = app.engine.stream_region(&name, rect)?;
            let mut hud = Hud::new(Layout::new(desktop, b, dpi), h as usize)?;
            let mut stitch = Stitcher::with_dpi(&first, dpi).unwrap();
            let mut joined = 0;
            let mut equal = 0;
            let mut returned = false;
            for n in (1..steps.len()).chain((0..steps.len() - 1).rev()) {
                window.paint(&sheet, steps[n])?;
                let start = Instant::now();
                loop {
                    assert!(
                        start.elapsed() < Duration::from_secs(1) && Instant::now() < deadline,
                        "{name} timeout step={n}"
                    );
                    if let Some(f) = stream.poll()? {
                        let state = stitch.push_at(f, Some(274));
                        let accepted = state == State::Good || stitch.at_reference_at(f, Some(274));
                        hud.update(
                            stitch.height(),
                            if accepted {
                                Status::Tracking
                            } else {
                                Status::Lost
                            },
                        )?;
                        if same_rgb(f.pixels(), frozen[n].pixels()) {
                            equal += usize::from(f.pixels() == frozen[n].pixels());
                            joined +=
                                usize::from(state == State::Good && stitch.position() == steps[n]);
                            returned = n == 0 && accepted && stitch.position() == 0;
                            break;
                        }
                    }
                    stream.step(&mut app.pump, Duration::from_millis(1))?;
                }
            }
            println!(
                "{name} dpi={dpi} side={side} byte_equal={equal}/10 joined={joined}/10 height={} returned={returned}",
                stitch.height()
            );
            if equal != 10 || joined != 10 || !returned || stitch.height() != 892 {
                failures += 1
            }
        }
    }
    assert_eq!(failures, 0);
    Ok(())
}

#[path = "../../../../../tools/scroll-corpus/chat.rs"]
mod chat;

#[test]
#[ignore = "brief synthetic chat windows only, no input or publication"]
fn live_chat() -> Result<()> {
    run_chat(false, false)
}
#[test]
#[ignore = "chat from the bottom with a temporary button and streaming text"]
fn live_upward_changes() -> Result<()> {
    run_chat(false, true)
}
#[test]
#[ignore = "synthetic chat scrolling from the bottom via Desktop Duplication, no input"]
fn live_chat_up() -> Result<()> {
    run_chat(true, false)
}

fn run_chat(up: bool, changes: bool) -> Result<()> {
    enable_per_monitor_dpi_v2()?;
    let mut app = App::new(QpcClock::new()?, true)?;
    ready(&mut app)?;
    let mut failures = 0;
    for index in 0..app.tab.screens.len() {
        let mut updates = Vec::new();
        let mut initial = Vec::new();
        let mut sessions = 0;
        let mut amber = 0;
        let mut complete = 0;
        let mut wrong = 0;
        let mut recovered = 0;
        let max_h = app.tab.screens[index].bounds.height;
        let sample = std::env::var_os("SCREENZ_SAMPLE").is_some();
        for c in chat::layouts().filter(|c| {
            c.h + 120 <= max_h
                && (!changes || c.narrow && c.h == 600 && c.glass)
                && (!up || c.narrow && c.glass && c.side && c.dark)
                && (!sample || c.narrow && c.glass && !c.side && !c.dark && c.h == 600)
        }) {
            if app.overlays.is_empty() {
                ready(&mut app)?;
            }
            let screen = &app.tab.screens[index];
            let (name, b, dpi) = (screen.name.clone(), screen.bounds, screen.dpi);
            let rect = Rect::new(90, 60, 900, c.h);
            let desktop = Rect::new(b.x + rect.x, b.y + rect.y, 900, c.h);
            let area = Area::new(0, 0, 900, c.h as i32);
            let mut page = Surface::new(900, 3500)?;
            page.fill(
                Area::new(0, 0, 900, 3500),
                if c.dark { 0x142436 } else { 0xf8f8f8 },
                0,
            );
            for i in 0..125 {
                for x in [8, 265] {
                    page.text(Area::new(x,i*28,if x==8{234}else{623},28),
                        &format!("Message {:05} / {:07}   Project notes {:06}   Today's report from team {}.",i+271,i*2735,i*173,i*117),18,if c.dark{0xdddddd}else{0x231f23},400,DT_LEFT);
                }
            }
            let source = page.pixels();
            let mut sheet = Surface::new(900, c.h as i32)?;
            let window = Plane::new(
                Area::new(desktop.x, desktop.y, 900, c.h as i32),
                true,
                false,
            )?;
            let deadline = Instant::now() + Duration::from_secs(12);
            let mut show = |y, i, overlay| -> Result<_> {
                let f = if changes || up {
                    c.layers(&source, y, i, 42, 110, 0)
                } else {
                    c.frame(&source, y, i)
                };
                sheet.image(area, &f);
                if overlay == 1 {
                    sheet.fill(Area::new(430, 430, 40, 40), 0x2f6fe4, 20);
                    sheet.text(
                        Area::new(430, 430, 40, 40),
                        "↓",
                        23,
                        0xffffff,
                        600,
                        windows::Win32::Graphics::Gdi::DT_CENTER,
                    );
                }
                if overlay == 2 {
                    sheet.fill(Area::new(265, 440, 600, 50), 0xdbe9ef, 0);
                    sheet.text(
                        Area::new(275, 440, 570, 50),
                        &format!("New reply {}  /  I will send the next version today.", i),
                        18,
                        0x153953,
                        400,
                        DT_LEFT,
                    );
                }
                window.paint(&sheet, 0)?;
                Ok(if overlay == 0 { f } else { sheet.pixels() })
            };
            let bottom = if up {
                1960
            } else if changes {
                600
            } else {
                0
            };
            let target = show(bottom, 0, 0)?;
            let first = loop {
                assert!(Instant::now() < deadline, "test page did not appear");
                app.pump
                    .run_for(&mut app.engine, Duration::from_millis(45))?;
                let first = freeze(&mut app, index, rect)?;
                if same_rgb(first.pixels(), target.pixels()) {
                    break first;
                }
            };
            app.retire();
            let mut stream = app.engine.stream_region(&name, rect)?;
            let layout = Layout::new(desktop, b, dpi);
            let mut hud = Hud::new(layout, c.h as usize)?;
            let mut panel = preview::Preview::new(layout)?.expect("space beside chat");
            let mut stitch = Stitcher::with_dpi(&first, dpi).unwrap();
            let mut good = true;
            sessions += 1;
            if changes {
                let mut low = 600;
                let mut refused = 0;
                for (i, (pos, overlay)) in [
                    (500, 0),
                    (400, 1),
                    (300, 1),
                    (400, 0),
                    (300, 0),
                    (200, 2),
                    (100, 2),
                    (200, 0),
                    (100, 0),
                    (250, 0),
                    (500, 0),
                    (600, 0),
                ]
                .into_iter()
                .enumerate()
                {
                    let expected = show(pos, i + 1, overlay)?;
                    loop {
                        assert!(Instant::now() < deadline, "upward test timeout");
                        if let Some(f) = stream.poll()?
                            && same_rgb(f.pixels(), expected.pixels())
                        {
                            let state = stitch.push(f);
                            if state == State::Good {
                                low = low.min(pos);
                                assert_eq!(stitch.position(), pos as i32 - 600);
                                let rows = stitch.assembled();
                                assert_eq!(rows.height() as u32, 1200 - low);
                                let x = if c.side { 1000 } else { 0 };
                                for r in 42..rows.height() as u32 - 110 {
                                    assert!(
                                        same_rgb(&rows.row(r)[x..], &source.row(low + r)[x..]),
                                        "wrong body row {} at step {i} {c:?}",
                                        low + r
                                    );
                                }
                                for d in 1..=110 {
                                    assert!(
                                        same_rgb(
                                            rows.row(rows.height() as u32 - d),
                                            target.row(c.h - d)
                                        ),
                                        "bottom moved {i} {d}"
                                    );
                                }
                            } else if !stitch.at_reference(f) {
                                assert_ne!(
                                    overlay,
                                    0,
                                    "clean frame refused at step {i}, {c:?} {:?}",
                                    stitch.rejection()
                                );
                                refused += 1;
                                amber += 1;
                            }
                            hud.update(
                                stitch.height(),
                                if state == State::Good {
                                    Status::Tracking
                                } else {
                                    Status::Lost
                                },
                            )?;
                            break;
                        }
                        stream.step(&mut app.pump, Duration::from_millis(1))?;
                    }
                }
                assert_eq!(low, 100);
                assert_eq!(stitch.position(), 0);
                println!(
                    "{name} {c:?} transient refusals={refused}/4 height={}",
                    stitch.height()
                );
                complete += 1;
                recovered += 1;
                continue;
            }
            let now = Instant::now();
            assert!(panel.prepare(&stitch, false, false, now));
            panel.present()?;
            initial.push(now.elapsed().as_secs_f64() * 1000.);
            if up {
                use screenz_stitch::Direction::*;
                wheel::check_live_registration(&hud);
                let mut control = Stitcher::with_dpi(&first, dpi).unwrap();
                let mut read = |y, i| -> Result<Bgra8Image> {
                    let target = show(y, i, 0)?;
                    loop {
                        assert!(Instant::now() < deadline, "live step {i}");
                        if let Some(f) = stream.poll()?
                            && same_rgb(f.pixels(), target.pixels())
                        {
                            return Ok(f.clone());
                        }
                        stream.step(&mut app.pump, Duration::from_millis(1))?;
                    }
                };
                let mut last = first.clone();
                let mut checkpoint = None;
                for (n, distance) in [60, 160, 240, 340].into_iter().enumerate() {
                    let f = read(bottom - distance, n + 1)?;
                    let result = stitch.push_timed(
                        &f,
                        None,
                        Some(Up),
                        Duration::from_millis([0, 120, 650, 760][n]),
                    );
                    assert_eq!(
                        result,
                        State::Good,
                        "{name} {c:?} shift={distance} cause={:?}",
                        stitch.rejection()
                    );
                    assert_eq!(stitch.position(), -(distance as i32));
                    hud.update(stitch.height(), Status::Tracking)?;
                    let at = Instant::now();
                    if panel.prepare(&stitch, true, false, at) {
                        panel.present()?;
                        updates.push(at.elapsed().as_secs_f64() * 1000.);
                    }
                    if distance <= 160 {
                        assert_eq!(control.push(&f), State::Good);
                    }
                    if distance == 160 {
                        // Auto-follow advances one line after two proved upward moves.
                        let incoming = read(bottom - distance + 28, 3)?;
                        assert_eq!(control.push(&incoming), State::Good);
                        assert_eq!(control.position(), -132);
                        assert_eq!(stitch.push_directed(&incoming, None, Some(Up)), State::Lost);
                        assert!(stitch.vetoed());
                        assert_eq!(stitch.height(), c.h as usize + 160);
                        hud.update(stitch.height(), Status::Lost)?;
                        let back = read(bottom - distance, 2)?;
                        let _ = stitch.push_directed(&back, None, Some(Up));
                        assert!(stitch.at_reference(&back));
                        checkpoint = Some(f.clone());
                    }
                    last = f;
                }
                for (i, distance) in [160, 0].into_iter().enumerate() {
                    assert!(stitch.undo());
                    assert_eq!(stitch.height(), (c.h + distance) as usize);
                    hud.update(stitch.height(), Status::Lost)?;
                    assert!(panel.prepare(&stitch, false, true, Instant::now()));
                    panel.present()?;
                    assert_eq!(stitch.push(&last), State::Lost);
                    let rows = stitch.assembled();
                    for y in 42..rows.height() as u32 - 110 {
                        assert!(
                            same_rgb(
                                &rows.row(y)[1000..],
                                &source.row(bottom - distance + y)[1000..]
                            ),
                            "body {y} {c:?}"
                        );
                    }
                    for y in 0..42 {
                        let edge = if distance == 0 {
                            &first
                        } else {
                            checkpoint.as_ref().unwrap()
                        };
                        assert!(same_rgb(rows.row(y), edge.row(y)), "header {y}");
                    }
                    for depth in 1..=120 {
                        assert!(
                            same_rgb(
                                rows.row(rows.height() as u32 - depth),
                                first.row(c.h - depth)
                            ),
                            "input {depth} after undo {} for {c:?}",
                            i + 1
                        );
                    }
                    for y in 0..rows.height() as u32 {
                        assert!(
                            (0..c.h).any(|v| rows.row(y)[..1000] == last.row(v)[..1000]),
                            "pane {y}"
                        );
                    }
                    last = read(bottom - distance, i + 5)?;
                    let _ = stitch.push(&last);
                    assert!(stitch.at_reference(&last));
                    hud.update(stitch.height(), Status::Tracking)?;
                }
                assert!(panel.shown());
                assert!(!stitch.undo());
                println!(
                    "{name} h={} incoming_auto_follow=28 vetoed=true up=340 undos=2 returned=true",
                    c.h
                );
                complete += 1;
                recovered += 1;
                continue;
            }
            for (i, pos) in chat::PATH.into_iter().chain([2000, 0]).enumerate().skip(1) {
                let expected = show(pos, i, 0)?;
                loop {
                    assert!(
                        Instant::now() < deadline,
                        "test stream timed out {c:?} step={i}"
                    );
                    if let Some(f) = stream.poll()? {
                        let state = stitch.push_at(f, Some(240));
                        let at = Instant::now();
                        if panel.prepare(&stitch, state == State::Good, false, at) {
                            panel.present()?;
                            updates.push(at.elapsed().as_secs_f64() * 1000.);
                        }
                        let accepted = matches!(state, State::Good | State::Blank(_))
                            || stitch.at_reference_at(f, Some(240));
                        hud.update(
                            stitch.height(),
                            if accepted {
                                Status::Tracking
                            } else {
                                Status::Lost
                            },
                        )?;
                        if same_rgb(expected.pixels(), f.pixels()) {
                            if state == State::Good && stitch.position() != pos as i32 {
                                wrong += 1
                            }
                            if i == 10 {
                                assert!(!accepted);
                            } else if i == 11 {
                                recovered += usize::from(accepted && stitch.position() == 0);
                            } else if !accepted {
                                if good && sessions < 4 {
                                    println!("rejected {c:?} step={i}");
                                }
                                amber += 1;
                                good = false;
                            }
                            break;
                        }
                    }
                    stream.step(&mut app.pump, Duration::from_millis(1))?;
                }
            }
            assert!(panel.shown());
            if good {
                let rows = stitch.assembled();
                let x = if c.side { 250 * 4 } else { 0 };
                for y in 42..rows.height() as u32 - 144 {
                    assert!(
                        same_rgb(&rows.row(y)[x..], &source.row(y)[x..]),
                        "bad body row {y} {c:?}"
                    );
                }
                // The bottom belongs to the furthest frame, before reversal.
                let last = c.frame(&source, 600, 5);
                for depth in 1..=120 {
                    assert!(
                        same_rgb(
                            &rows.row(rows.height() as u32 - depth)[x..],
                            &last.row(c.h - depth)[x..]
                        ),
                        "footer at {depth} {c:?}"
                    );
                }
            }
            complete += usize::from(
                good && stitch.height() == c.h as usize + 600 && stitch.position() == 0,
            );
        }
        println!(
            "display={} sessions={sessions} complete={complete} amber={amber} wrong={wrong} recovered={recovered}",
            index + 1
        );
        for (name, times) in [("initial", &mut initial), ("update", &mut updates)] {
            times.sort_by(f64::total_cmp);
            if !times.is_empty() {
                println!(
                    "preview {name} n={} median={:.3}ms p95={:.3}ms",
                    times.len(),
                    times[times.len() / 2],
                    times[times.len() * 95 / 100]
                );
            }
        }
        failures += wrong + sessions - complete + sessions - recovered;
    }
    assert_eq!(failures, 0);
    Ok(())
}

#[test]
#[ignore = "temporary ClearType chat windows, including a changing input area and stationary gap"]
fn live_foreign() -> Result<()> {
    enable_per_monitor_dpi_v2()?;
    let mut app = App::new(QpcClock::new()?, true)?;
    ready(&mut app)?;
    let mut failed = 0;
    for index in 0..app.tab.screens.len() {
        let mut page = Surface::new(900, 9000)?;
        let dark = index == 0;
        page.fill(
            Area::new(0, 0, 900, 9000),
            if dark { 0x142436 } else { 0xf8f8f8 },
            0,
        );
        for i in 0..320 {
            for x in [8, 265] {
                page.text(Area::new(x,i*28,if x==8{234}else{623},28),&format!("Message {:05} / {:07}   Project notes {:06}   Today's report from team {}.",i+271,i*2735,i*173,i*117),18,if dark{0xdddddd}else{0x231f23},400,DT_LEFT);
            }
        }
        let src = page.pixels();
        drop(page);
        for (case, label) in chat::CASES.into_iter().chain(["gap"]).enumerate() {
            if app.overlays.is_empty() {
                ready(&mut app)?;
            }
            let screen = &app.tab.screens[index];
            let (name, b, dpi) = (screen.name.clone(), screen.bounds, screen.dpi);
            let c = chat::Chat {
                h: 600,
                narrow: true,
                dark,
                side: case < 8,
                glass: true,
            };
            let rect = Rect::new(104, 88, 900, c.h);
            let area = Area::new(0, 0, 900, 600);
            let sheet = Surface::new(900, 600)?;
            let window = Plane::new(Area::new(b.x + 104, b.y + 88, 900, 600), true, false)?;
            let deadline = Instant::now() + Duration::from_secs(18);
            let ys = if case == 8 {
                vec![0, 200, 200]
            } else {
                chat::positions(case, 1 + index).to_vec()
            };
            let show = |pos: u32, i: usize| -> Result<Bgra8Image> {
                let mut f = if case == 8 {
                    src.crop(Rect::new(0, pos as i32, 900, 600))?
                } else {
                    c.scene(&src, pos, case, i)
                };
                if case == 8 && i > 0 {
                    f.pixels_mut()[410 * 3600..490 * 3600].fill(255);
                    if i == 2 {
                        for y in 430..470 {
                            f.pixels_mut()[3600 * y + 1720..3600 * y + 1880].fill(45);
                        }
                    }
                }
                sheet.image(area, &f);
                window.paint(&sheet, 0)?;
                Ok(f)
            };
            let target = show(ys[0], 0)?;
            let first = loop {
                assert!(Instant::now() < deadline, "initial page timeout");
                app.pump
                    .run_for(&mut app.engine, Duration::from_millis(45))?;
                let f = freeze(&mut app, index, rect)?;
                if same_rgb(f.pixels(), target.pixels()) {
                    break f;
                }
            };
            app.retire();
            let mut stream = app.engine.stream_region(&name, rect)?;
            let mut stitch = Stitcher::with_dpi(&first, dpi).unwrap();
            let (mut wrong, mut amber, mut dirty) = (0, 0, 0);
            let mut clean = vec![false; 9000];
            let (mut low, mut high) = (ys[0], ys[0]);
            for (i, &pos) in ys.iter().enumerate() {
                if i > 0 {
                    let expected = show(pos, i)?;
                    loop {
                        assert!(Instant::now() < deadline, "{name} {label} frame {i}");
                        if let Some(f) = stream.poll()?
                            && same_rgb(f.pixels(), expected.pixels())
                        {
                            let state = stitch.push(f);
                            if state == State::Good {
                                wrong +=
                                    usize::from(stitch.position() != pos as i32 - ys[0] as i32);
                                low = low.min(pos);
                                high = high.max(pos);
                            } else if case != 8 || i != 2 {
                                if amber == 0 {
                                    println!("first refusal {label} {i} {:?}", stitch.rejection());
                                }
                                amber += 1;
                            }
                            break;
                        }
                        stream.step(&mut app.pump, Duration::from_millis(1))?;
                    }
                }
                if case != 8 {
                    let (foot, button, streaming) = chat::controls(case, i);
                    let end = 600 - foot;
                    for y in 42..end {
                        if !(button && (end - 60..end - 20).contains(&y)
                            || streaming && y >= end - 48)
                        {
                            clean[pos as usize + y] = true;
                        }
                    }
                }
            }
            drop(stream);
            drop(window);
            let rows = stitch.assembled();
            if case == 8 {
                for y in 630..670 {
                    dirty += usize::from(
                        rows.height() <= y
                            || !rows.row(y as u32)[1720..1880]
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .all(|p| p[..3] == [255; 3]),
                    );
                }
            } else {
                for y in 42..rows.height() - 110 {
                    let j = low as usize + y;
                    if clean[j]
                        && !same_rgb(&rows.row(y as u32)[1000..], &src.row(j as u32)[1000..])
                    {
                        dirty += 1;
                    }
                }
            }
            let complete = high - low == ys[0].abs_diff(*ys.last().unwrap())
                && stitch.height() == (600 + high - low) as usize;
            println!(
                "{name} {label} complete={complete} amber={amber} wrong={wrong} dirty={dirty}"
            );
            failed += usize::from(!complete || amber > 2 || wrong + dirty != 0);
        }
    }
    assert_eq!(failed, 0);
    Ok(())
}

#[test]
#[ignore = "Posts only to a temporary Screenz window. No clipboard or injected input."]
fn live_auto() -> Result<()> {
    use super::super::{
        auto::{Input, Method, NOTCH},
        target,
    };
    struct PageInput {
        hwnd: HWND,
        center: POINT,
    }
    impl Input for PageInput {
        fn check(&self) -> std::result::Result<(), Pause> {
            if hud::TEST_DOCUMENT
                .get()
                .is_some_and(|(w, _)| w == self.hwnd)
            {
                Ok(())
            } else {
                Err(Pause::Target)
            }
        }
        fn send(&mut self, method: Method, units: i32) -> std::result::Result<bool, Pause> {
            self.check()?;
            if method != Method::Posted {
                return Err(Pause::Unavailable);
            }
            target::post(self.hwnd, self.center, units).map(|()| true)
        }
    }
    enable_per_monitor_dpi_v2()?;
    let mut app = App::new(QpcClock::new()?, true)?;
    ready(&mut app)?;
    let (w, h, total) = (800, 800, 10000);
    let doc = synthetic(w, total);
    let surface = Surface::new(w as i32, total as i32)?;
    surface.image(Area::new(0, 0, w as i32, total as i32), &doc);
    unsafe {
        GdiFlush().ok()?;
    }
    for index in 0..app.tab.screens.len() {
        if app.overlays.is_empty() {
            ready(&mut app)?;
        }
        let display = &app.tab.screens[index];
        let name = display.name.clone();
        let hz = app
            .engine
            .displays()
            .into_iter()
            .find(|d| d.device_name == name)
            .unwrap()
            .refresh_hz;
        let rect = Rect::new(120, 72, w, h);
        let desktop = Rect::new(display.bounds.x + rect.x, display.bounds.y + rect.y, w, h);
        let layout = Layout::new(desktop, display.bounds, display.dpi);
        let area = Area::new(desktop.x, desktop.y, w as i32, h as i32);
        let window = Plane::new(area, true, false)?;
        let deadline = Instant::now() + Duration::from_secs(14);
        window.paint(&surface, 0)?;
        let first = loop {
            assert!(Instant::now() < deadline);
            app.pump
                .run_for(&mut app.engine, Duration::from_millis(30))?;
            let f = freeze(&mut app, index, rect)?;
            if same_rgb(f.pixels(), &doc.pixels()[..f.pixels().len()]) {
                break f;
            }
        };
        app.retire();
        let mut hud = Hud::new(layout, h as usize)?;
        let mut preview = preview::Preview::new(layout)?;
        let mut stream = app.engine.stream_region(&name, rect)?;
        let mut stitch = Stitcher::new(&first).unwrap();
        let mut pos = 0;
        wheel::check_live_registration(&hud);
        hud::TEST_DOCUMENT.set(Some((window.hwnd, 0)));
        let mut run = Run::new(
            PageInput {
                hwnd: window.hwnd,
                center: POINT {
                    x: desktop.x + 400,
                    y: desktop.y + 400,
                },
            },
            hz,
        );
        let start = Instant::now();
        let mut sent = 0;
        loop {
            assert!(Instant::now() < deadline, "own window timeout");
            let (_, units) = hud::TEST_DOCUMENT.replace(Some((window.hwnd, 0))).unwrap();
            if units != 0 {
                sent += 1;
                pos = (pos + units * 100 / NOTCH).clamp(0, (total - h) as i32);
                window.paint(&surface, pos)?;
            }
            let changed = stream.poll()?.is_some();
            let mut action = run.tick(start.elapsed(), changed, stream.pending(), false);
            if let Action::Join(predicted) = action {
                let frame = stream.latest().unwrap();
                let old = stitch.position();
                let state = if run.forward_request() {
                    stitch.push_forward(frame, predicted, start.elapsed())
                } else {
                    stitch.push_timed(frame, None, None, start.elapsed())
                };
                if state == State::Good {
                    assert_eq!(stitch.position(), pos);
                }
                let sample =
                    observation(state, stitch.position() - old, !stitch.at_reference(frame));
                action = run.observe(sample, stitch.body_height());
                if let Some(panel) = preview.as_mut()
                    && panel.prepare(&stitch, state == State::Good, false, Instant::now())
                {
                    panel.present()?;
                }
            }
            match action {
                Action::Publish => break,
                Action::Pause(why) => panic!("stopped at {pos}: {why:?}"),
                _ => {}
            }
            hud.update(
                stitch.height(),
                if run.recovering() {
                    Status::Retrying
                } else {
                    Status::Auto
                },
            )?;
            if stream.step(&mut app.pump, Duration::from_millis(4))? == PumpStatus::Quit {
                return Err("quit".into());
            }
        }
        let elapsed = start.elapsed();
        hud::TEST_DOCUMENT.set(None);
        drop(window);
        drop(stream);
        assert_eq!(stitch.height(), total as usize);
        assert!((0..total).all(|y| same_rgb(stitch.assembled().row(y), doc.row(y))));
        println!("{name} {hz} Hz, {sent} posts, {total} rows, RGB exact, {elapsed:?}");
        assert!(elapsed < Duration::from_secs(5));
    }
    Ok(())
}
