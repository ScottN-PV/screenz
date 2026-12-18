//! Passive capture-path timings. No window is uncloaked. No clipboard API is called.
use crate::{Result, clipboard::Publication};
use screenz_core::{Rect, summarize};
use screenz_win::{
    CaptureEngine, EngineConfig, MessagePump, OverlayConfig, OverlayScene, PumpStatus, QpcClock,
};
use std::time::{Duration, Instant};

fn until(
    engine: &mut CaptureEngine,
    pump: &mut MessagePump,
    overlay: Option<screenz_win::OverlayId>,
    mut done: impl FnMut(&mut CaptureEngine) -> Result<bool>,
) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(3);
    while !done(engine)? {
        let wait = match overlay {
            Some(id) => engine.overlay_wait(id)?,
            None => Duration::from_micros(250),
        };
        if Instant::now() >= end || pump.step(engine, wait)? == PumpStatus::Quit {
            return Err("passive benchmark interrupted or timed out".into());
        }
    }
    Ok(())
}

pub fn run(clock: QpcClock) -> Result<()> {
    let mut engine = CaptureEngine::new(EngineConfig::default())?;
    let mut pump = MessagePump::new()?;
    until(&mut engine, &mut pump, None, |e| Ok(e.all_displays_ready()))?;
    let display = engine
        .displays()
        .into_iter()
        .find(|d| d.is_primary)
        .ok_or("no primary display")?;
    let (width, height) = (display.bounds.width, display.bounds.height);
    let name = &display.device_name;
    let config = OverlayConfig {
        measure_draw_completion: true,
        ..Default::default()
    };
    let overlay = engine.create_overlay(name, config)?;
    println!(
        "Primary {width}x{height}. Cloaked. 31 samples after 3 warmups. Milliseconds, median/p95."
    );
    for (w, h) in [(800, 600), (1920, 1080), (width, height)] {
        if w > width || h > height {
            continue;
        }
        let rect = Rect::new(((width - w) / 2) as i32, ((height - h) / 2) as i32, w, h);
        let mut samples = Vec::new();
        let mut timeouts = 0;
        for n in 0..34 {
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.overlay_can_present(overlay)?)
            })?;
            let start = clock.now();
            let id = engine.trigger_desktop(name)?;
            let freeze = clock.now();
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.stage_overlay(overlay, id, &OverlayScene::default())?)
            })?;
            let stage = clock.now();
            if n == 0 {
                println!("Draw wait {:?}", engine.overlay_wait(overlay)?);
            }
            let deadline = Instant::now() + crate::stage_budget(display.refresh_hz);
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.overlay_draw_completed(overlay)?)
            })?;
            let drawn = clock.now();
            while !engine.overlay_can_present(overlay)? {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    timeouts += usize::from(n >= 3);
                    break;
                }
                if pump.step(&mut engine, remaining)? == PumpStatus::Quit {
                    return Err("benchmark interrupted".into());
                }
            }
            let token = clock.now();
            engine.advance_selection(id, overlay)?;
            if n == 0 {
                println!("Copy wait {:?}", engine.overlay_wait(overlay)?);
            }
            let mut redrawn = false;
            until(&mut engine, &mut pump, Some(overlay), |e| {
                if !redrawn && e.overlay_can_present(overlay)? {
                    redrawn = true;
                    e.redraw_selection(
                        id,
                        overlay,
                        &OverlayScene {
                            selection: Some(rect),
                            ..Default::default()
                        },
                    )?;
                }
                Ok(e.advance_selection(id, overlay)?)
            })?;
            let ready = clock.now();
            let mut block = None;
            until(&mut engine, &mut pump, Some(overlay), |e| {
                if let Some(pixels) = e.selection_pixels(id, overlay, rect)? {
                    block = Some(Publication::prepare(&pixels)?);
                }
                Ok(block.is_some())
            })?;
            let dib = clock.now();
            std::hint::black_box(&block);
            drop(block);
            let rearm = clock.now();
            let last = crate::last_image(&mut engine, id, overlay, rect)?;
            std::hint::black_box(&last);
            engine.end_capture(id)?;
            let reset = clock.since_ms(rearm);
            let id = engine.trigger_desktop(name)?;
            let before = clock.now();
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.selection_pixels(id, overlay, rect)?.is_some())
            })?;
            let region = clock.since_ms(before);
            engine.end_capture(id)?;

            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.overlay_can_present(overlay)?)
            })?;
            let id = engine.trigger_desktop(name)?;
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.stage_overlay(overlay, id, &OverlayScene::default())?)
            })?;
            until(&mut engine, &mut pump, Some(overlay), |e| {
                Ok(e.overlay_draw_completed(overlay)?)
            })?;
            let release = clock.now();
            engine.advance_selection(id, overlay)?;
            until(&mut engine, &mut pump, Some(overlay), |e| {
                if let Some(view) = e.selection_pixels(id, overlay, rect)? {
                    let item = Publication::prepare(&view)?;
                    std::hint::black_box(&item);
                    return Ok(true);
                }
                Ok(false)
            })?;
            let early = clock.since_ms(release);
            engine.end_capture(id)?;
            if n >= 3 {
                samples.push([
                    clock.elapsed_ms(start, freeze),
                    clock.elapsed_ms(start, stage),
                    clock.elapsed_ms(start, drawn),
                    clock.elapsed_ms(drawn, token),
                    clock.elapsed_ms(drawn, ready),
                    region,
                    clock.elapsed_ms(ready, dib),
                    early,
                    reset,
                ]);
            }
        }
        print!("{w}x{h}");
        for (i, label) in [
            "freeze", "stage", "draw", "token", "full", "region", "DIB", "early", "rearm",
        ]
        .iter()
        .enumerate()
        {
            let s = summarize(&samples.iter().map(|r| r[i]).collect::<Vec<_>>()).unwrap();
            print!(" {label}={:.3}/{:.3}", s.median, s.p95);
        }
        println!(" stage_timeouts={timeouts}");
    }
    Ok(())
}
