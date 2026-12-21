mod auto;
mod hud;
mod preview;
mod record;
mod target;
use record::{Record, Stop};
#[cfg(test)]
mod tests;
pub(crate) mod wheel;

use super::*;
use crate::{geometry::Zone, history::SaveState};
use auto::{Action, Observation, Pause, Run};
use hud::{Choice, Hud, Layout, Status};
use screenz_core::{Bgra8Image, Rect};
use screenz_stitch::{State, Stitcher};

const IDLE: Duration = Duration::from_secs(120);
fn pointer_row(selection: Rect, point: Option<(i32, i32)>) -> Option<i32> {
    point
        .filter(|&(x, y)| selection.contains_point(x, y))
        .map(|(_, y)| y - selection.y)
}
fn automatic(full: bool, elapsed: Duration) -> Option<Status> {
    if full {
        Some(Status::Limit)
    } else if elapsed >= IDLE {
        Some(Status::Timeout)
    } else {
        None
    }
}

// Raw modifier input can stop Auto in an earlier dispatch than WM_HOTKEY.
#[derive(Default)]
struct TriggerGuard(Option<Instant>);
impl TriggerGuard {
    fn pause(&mut self, now: Instant) {
        self.0 = Some(now);
    }
    fn refresh(&mut self, now: Instant, held: bool) {
        if let Some(at) = self.0 {
            if held {
                self.pause(now);
            } else if now.saturating_duration_since(at) > Duration::from_millis(700) {
                self.0 = None;
            }
        }
    }
    fn trigger(&mut self, running: bool) -> Choice {
        let delayed = self.0.take().is_some();
        if running || delayed {
            Choice::Stop
        } else {
            Choice::Done
        }
    }
}

fn observation(state: State, delta: i32, lost: bool) -> Observation {
    if state == State::Good && delta != 0 {
        Observation::Moved(delta)
    } else if lost || matches!(state, State::Blank(_)) {
        Observation::Lost
    } else {
        Observation::Still
    }
}

fn progress(previous: Status, accepted: bool, at_reference: bool, grew: bool) -> (Status, bool) {
    if accepted || at_reference {
        (Status::Tracking, grew || previous == Status::Lost)
    } else {
        (Status::Lost, false)
    }
}

const CLICK_GUARD: Duration = Duration::from_millis(700);

fn result_duration(reason: Option<Status>, copied: bool) -> Duration {
    match (reason, copied) {
        (None | Some(Status::Finished), true) => CLICK_GUARD,
        _ => Duration::from_millis(1600),
    }
}

fn outcome(reason: Option<Status>, copied: bool, state: SaveState) -> Status {
    let hint = if !copied {
        "Clipboard failed"
    } else if reason.is_none() {
        "Done"
    } else if reason == Some(Status::Finished) {
        "End of page"
    } else if reason == Some(Status::Timeout) {
        "No progress for 120 s"
    } else {
        "Capture limit reached"
    };
    let label = match (copied, state) {
        (true, SaveState::Saved) => "Copied and saved",
        (true, SaveState::Failed) => "Copied - save failed",
        (true, SaveState::Queued) => "Copied - queued",
        (true, SaveState::Off) => "Copied - history off",
        (false, SaveState::Saved) => "Saved in history",
        (false, SaveState::Queued) => "Queued for history",
        (false, SaveState::Off) => "History off - not saved",
        (false, SaveState::Failed) => "History save failed",
    };
    Status::Result(hint, label)
}

enum End {
    Cancel(Option<Box<Hud>>),
    Publish(Box<Hud>, Option<Status>),
}

pub(crate) fn keep_interrupted(
    history: &mut history::History,
    stitch: Stitcher,
    reason: &dyn std::fmt::Display,
) -> history::Receipt {
    log::recovered(format!("scroll stopped: {reason}"));
    history.shared.cancel_copy();
    history.enqueue_scroll(stitch.into_rows())
}

fn finish_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Trigger(_) | Event::Scroll(_) | Event::Down(Zone::Scroll, _)
    )
}
#[test]
fn either_hotkey_finishes_live_scroll() {
    assert!(finish_event(&Event::Scroll(123)));
    assert!(finish_event(&Event::Trigger(123)));
    assert!(!finish_event(&Event::History));
}
fn is_session_widget_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Pointer(_, _)
            | Event::Leave
            | Event::HoverTip
            | Event::OpenNow
            | Event::Tick
            | Event::AnimChanged
            | Event::Release(_)
    )
}

impl App {
    fn scroll_start(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
        rect: Rect,
    ) -> Result<Bgra8Image> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(view) = self.engine.selection_pixels(id, overlay, rect)? {
                return Ok(view.to_image()?);
            }
            if Instant::now() >= deadline {
                return Err("scroll selection readback timed out".into());
            }
            if self
                .pump
                .step(&mut self.engine, Duration::from_micros(300))?
                == PumpStatus::Quit
            {
                self.quit = true;
                return Err("exit during scroll readback".into());
            }
        }
    }

    pub(super) fn scroll_capture(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
        rect: Rect,
        initial_pointer: Option<(i32, i32)>,
    ) -> Result<bool> {
        let first = self.scroll_start(id, overlay, rect);
        let ended = self.engine.end_capture(id);
        let first = first?;
        let index = self
            .overlays
            .iter()
            .position(|o| o.id == overlay)
            .ok_or("scroll display missing")?;
        self.retire();
        let screen = &self.tab.screens[index];
        let bounds = screen.bounds;
        let name = screen.name.clone();
        let selection = Rect::new(
            rect.x + bounds.x,
            rect.y + bounds.y,
            rect.width,
            rect.height,
        );
        let dpi = screen.dpi;
        let layout = Layout::new(selection, bounds, dpi);
        let mut record = Record::new(rect, dpi);
        let session_start = Instant::now();
        let stitch = Stitcher::with_dpi(&first, dpi)
            .ok_or("scroll region exceeds limits")?
            .with_pointer(pointer_row(selection, initial_pointer));
        drop(first);
        self.tab.live().replace(Some(stitch));
        let result = ended
            .map_err(Into::into)
            .and_then(|()| self.live_session(layout, selection, &name, rect, &mut record));
        record.duration = session_start.elapsed();
        // WM_ENDSESSION can transfer ownership and drain the writer during message dispatch.
        let Some(stitch) = self.tab.live().take() else {
            record.stop = Stop::SignOut;
            return Ok(false);
        };
        let (mut hud, reason) = match result {
            Ok(End::Cancel(pill)) => {
                record.stop = Stop::Cancel;
                if let Some(mut hud) = pill {
                    let height = stitch.height();
                    drop(stitch);
                    hud.finish();
                    self.hold_result(&mut hud, height, CLICK_GUARD, || {
                        Status::Result("Canceled", "No image copied")
                    })?;
                }
                return Ok(false);
            }
            Ok(End::Publish(hud, why)) => (hud, why),
            Err(err) => {
                if self.quit {
                    record.stop = Stop::Quit;
                }
                self.interrupted = Some(keep_interrupted(&mut self.history, stitch, &err));
                return Ok(false);
            }
        };
        record.auto_finished = reason == Some(Status::Finished);
        hud.finish();
        let image = stitch.into_rows();
        let height = image.height();
        let copy_path = self.tab.config.after.copy_path
            && self.tab.config.history
            && !self.tab.config.history_error;
        let item = Publication::from_scroll(&image);
        let (mut receipt, guard, item) = if copy_path {
            let (receipt, path_rx) = self.history.enqueue_scroll_with_path(image);
            let saved = self.wait_history_path(path_rx, Duration::from_secs(3));
            let item = item.map(|mut dib| {
                dib.reset_retry();
                match saved {
                    Some(ref p) if p.is_file() => dib.with_saved_path(p),
                    _ => dib,
                }
            });
            (receipt, None, item)
        } else {
            let (receipt, guard) = self.history.protect_scroll(image);
            (receipt, Some(guard), item)
        };
        self.watchdog.renew()?;
        let result = item
            .map_err(Into::into)
            .and_then(|dib| self.publish_scroll(dib));
        drop(guard);
        let copied = match result {
            Ok(false) => {
                self.interrupted = Some(receipt);
                return Ok(false);
            }
            Ok(true) => {
                record.stop = match reason {
                    Some(Status::Limit) => Stop::Limit,
                    Some(Status::Timeout) => Stop::Timeout,
                    _ => Stop::Done,
                };
                self.sound.scroll_success();
                self.history.shared.cancel_copy();
                true
            }
            Err(e) => {
                record.stop = Stop::Clipboard;
                log::recovered(format!("scroll clipboard: {e}"));
                false
            }
        };
        self.hold_result(&mut hud, height, result_duration(reason, copied), || {
            outcome(reason, copied, receipt.state())
        })?;
        Ok(copied)
    }

    fn hold_result(
        &mut self,
        hud: &mut Hud,
        height: usize,
        duration: Duration,
        mut status: impl FnMut() -> Status,
    ) -> Result<()> {
        if self.quit
            || self.epoch != self.engine.system_events_seen()
            || !safety::on_input_desktop()
        {
            return Ok(());
        }
        self.tab.restore_if_hidden()?;
        let until = Instant::now() + duration;
        while Instant::now() < until {
            hud.update(height, status())?;
            while let Some(event) = self.tab.poll() {
                match event {
                    Event::Quit => {
                        self.quit = true;
                        return Ok(());
                    }
                    Event::Menu => {
                        self.tab.handle(event)?;
                    }
                    e if is_session_widget_event(&e) => {
                        self.tab.handle(e)?;
                    }
                    Event::Cancel | Event::Resize => return Ok(()),
                    Event::Trigger(time)
                    | Event::TriggerShare(time)
                    | Event::Scroll(time)
                    | Event::Down(Zone::Region, time)
                    | Event::Down(Zone::Scroll, time) => {
                        if self.rearm.duplicate(self.clock, time) {
                            continue;
                        }
                        self.rearm.begin();
                        self.rearm.request(
                            Instant::now(),
                            time,
                            matches!(event, Event::Scroll(_) | Event::Down(Zone::Scroll, _)),
                            matches!(event, Event::TriggerShare(_)),
                        );
                        return Ok(());
                    }
                    _ => {}
                }
            }
            self.tab.tick()?;
            if hud.choice().is_some()
                || self.epoch != self.engine.system_events_seen()
                || !safety::on_input_desktop()
                || safety::escape_pressed(unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) })
            {
                break;
            }
            let wait = self.tab.motion_wait(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(30)),
            );
            if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                self.quit = true;
                break;
            }
        }
        Ok(())
    }

    fn live_session(
        &mut self,
        layout: Layout,
        selection: Rect,
        name: &str,
        rect: Rect,
        record: &mut Record,
    ) -> Result<End> {
        if self.epoch != self.engine.system_events_seen() {
            return Err("session changed".into());
        }
        self.tab.show(false)?;
        if self.tab.overlaps(selection) {
            self.tab.hide();
        }
        let mut layout = layout;
        let key = self.tab.finish_key();
        layout.pass &= !key.is_empty();
        let mut hud = Hud::with_key(layout, rect.height as usize, key)?;
        let mut preview = preview::Preview::new(layout).unwrap_or_else(|e| {
            log::recovered(format!("scroll preview: {e}"));
            None
        });
        let refresh = self
            .engine
            .displays()
            .into_iter()
            .find(|d| d.device_name == name)
            .map_or(60, |d| d.refresh_hz.max(1));
        let binding = target::Binding::at(selection);
        let mut run: Option<Run<target::Target>> = None;
        let mut trigger = TriggerGuard::default();
        let mut notice = None;
        let mut stream = self.engine.stream_region(name, rect)?;
        let _wheel = hud.wheel_sink();
        let started = Instant::now();
        let mut last = started;
        let mut status = Status::Tracking;
        let mut finishing = None;
        let mut auto_done = false;
        let reason = loop {
            self.watchdog.renew()?;
            let mut choice = hud.choice();
            if choice == Some(Choice::Cancel) {
                return Ok(End::Cancel(Some(Box::new(hud))));
            }
            let buffered = run.as_ref().is_some_and(Run::buffered);
            let was_running = run.is_some();
            if trigger.0.is_some() {
                let held = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
                    .iter()
                    .any(|k| unsafe { GetAsyncKeyState(k.0.into()) } < 0);
                trigger.refresh(Instant::now(), held);
            }
            while let Some(event) = self.tab.poll() {
                match event {
                    e if finish_event(&e) => choice = Some(trigger.trigger(was_running)),
                    Event::Menu => {
                        if run.take().is_some() {
                            notice = Some(Pause::Manual);
                        }
                        self.tab.handle(event)?;
                        continue;
                    }
                    e if is_session_widget_event(&e) => {
                        self.tab.handle(e)?;
                    }
                    Event::Cancel => return Ok(End::Cancel(None)),
                    Event::Resize => return Err("display changed".into()),
                    Event::Quit => {
                        self.quit = true;
                        return Err("quit during scroll".into());
                    }
                    _ => {}
                }
            }
            if !safety::on_input_desktop() {
                return Err("input desktop unavailable".into());
            }
            if safety::escape_pressed(unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) }) {
                return Ok(End::Cancel(None));
            }
            if was_running && (choice.is_some() || hud.interrupted()) {
                run = None;
                notice = Some(Pause::Manual);
            }
            let starting = !was_running && choice == Some(Choice::Auto);
            if starting && !layout.pass && finishing.is_none() && !hud.interrupted() {
                notice = if status == Status::Lost {
                    Some(Pause::Lost)
                } else {
                    match target::Target::start(selection, hud.hwnd(), binding) {
                        Ok(target) => {
                            trigger = TriggerGuard::default();
                            record.auto_runs += 1;
                            run = Some(Run::new(target, refresh));
                            None
                        }
                        Err(reason) => Some(reason),
                    }
                };
            }
            let attempted = was_running || starting;
            let mut undone = false;
            if choice == Some(Choice::Undo) && finishing.is_none() {
                let mut live = self.tab.live().borrow_mut();
                let stitch = live.as_mut().ok_or("session ended")?;
                if stitch.undo() {
                    undone = true;
                    notice = None;
                    record.undo(stitch.height(), status);
                    status = Status::Lost;
                    last = Instant::now();
                }
            }
            let changed = stream.poll()?.is_some();
            let mut predict = None;
            let process = if let Some(active) = run.as_mut() {
                if last.elapsed() >= IDLE {
                    break Some(Status::Timeout);
                }
                match active.tick(
                    started.elapsed(),
                    changed,
                    stream.pending(),
                    hud.interrupted(),
                ) {
                    Action::Sent(method) => {
                        record.sent(method);
                        false
                    }
                    Action::Wait => false,
                    Action::Join(step) => {
                        predict = step;
                        true
                    }
                    Action::Publish => {
                        run = None;
                        auto_done = true;
                        choice = Some(Choice::Done);
                        false
                    }
                    Action::Pause(reason) => {
                        run = None;
                        notice = Some(reason);
                        changed || buffered
                    }
                }
            } else {
                changed || (buffered && !undone)
            };
            let frame = if process { stream.latest() } else { None };
            let (height, full, paint) = {
                let mut joined = false;
                let mut live = self.tab.live().borrow_mut();
                let stitch = live.as_mut().ok_or("session ended")?;
                if let Some(frame) = frame {
                    let height = stitch.height();
                    let pointer = pointer_row(selection, screenz_win::cursor_position());
                    let start = Instant::now();
                    let prior = stitch.position();
                    let time = start.duration_since(started);
                    let state =
                        if pointer.is_none() && run.as_ref().is_some_and(Run::forward_request) {
                            stitch.push_forward(frame, predict, time)
                        } else {
                            stitch.push_timed(
                                frame,
                                pointer,
                                if run.is_some() { None } else { hud.direction() },
                                time,
                            )
                        };
                    joined = state == State::Good;
                    let elapsed = start.elapsed();
                    let accepted = matches!(state, State::Good | State::Blank(_));
                    let (next, advanced) = progress(
                        status,
                        accepted,
                        !accepted && !stitch.vetoed() && stitch.at_reference_at(frame, pointer),
                        stitch.height() > height,
                    );
                    record.frame(
                        elapsed,
                        state,
                        (status, next),
                        stitch.rejection(),
                        stitch.height(),
                    );
                    if advanced {
                        last = Instant::now();
                    }
                    if let Some(active) = run.as_mut() {
                        let sample =
                            observation(state, stitch.position() - prior, next == Status::Lost);
                        let decision = if state == State::Lost
                            && stitch.rejection() == screenz_stitch::Rejection::Ambiguous
                            && active.forward_request()
                        {
                            Action::Pause(Pause::Lost)
                        } else {
                            active.observe(sample, stitch.body_height())
                        };
                        match decision {
                            Action::Pause(reason) => {
                                run = None;
                                notice = Some(reason);
                            }
                            Action::Publish => {
                                run = None;
                                auto_done = true;
                                choice = Some(Choice::Done);
                            }
                            _ => {}
                        }
                    } else if joined && !was_running {
                        notice = None;
                    }
                    status = next;
                }
                let paint = preview
                    .as_mut()
                    .is_some_and(|p| p.prepare(stitch, joined, undone, Instant::now()));
                (stitch.height(), stitch.full(), paint)
            };
            if paint
                && let Some(panel) = &preview
                && let Err(e) = panel.present()
            {
                log::recovered(format!("scroll preview: {e}"));
                preview = None;
            }
            if attempted && run.is_none() {
                if was_running && choice.is_none() && notice == Some(Pause::Manual) {
                    trigger.pause(Instant::now());
                }
                hud.guard_restart();
            }
            let shown = match &run {
                Some(active) if active.recovering() => Status::Retrying,
                Some(_) => Status::Auto,
                None if auto_done => Status::Finished,
                None if status == Status::Lost && notice.is_some() => Status::Paused(Pause::Lost),
                None if status == Status::Lost => Status::Lost,
                None => notice.map_or(status, Status::Paused),
            };
            hud.update(height, shown)?;
            if let Some(why) = automatic(full, last.elapsed()) {
                hud.update(height, why)?;
                break Some(why);
            }
            if choice == Some(Choice::Done) && finishing.is_none() {
                self.rearm.done(self.clock);
                finishing.get_or_insert(Instant::now() + Duration::from_millis(60));
            }
            if finishing.is_some_and(|deadline| !stream.pending() || Instant::now() >= deadline) {
                break auto_done.then_some(Status::Finished);
            }
            self.tab.tick()?;
            let wait = self
                .tab
                .motion_wait(finishing.map_or(Duration::from_millis(4), |end| {
                    end.saturating_duration_since(Instant::now())
                }));
            if stream.step(&mut self.pump, wait)? == PumpStatus::Quit {
                self.quit = true;
                return Err("pump quit during scroll".into());
            }
        };
        drop(stream);
        Ok(End::Publish(Box::new(hud), reason))
    }
    fn publish_scroll(&mut self, mut item: Publication) -> Result<bool> {
        loop {
            if !safety::on_input_desktop() || self.epoch != self.engine.system_events_seen() {
                return Ok(false);
            }
            while let Some(event) = self.tab.poll() {
                match event {
                    Event::Quit => {
                        self.quit = true;
                        return Ok(false);
                    }
                    e if is_session_widget_event(&e) => {
                        self.tab.handle(e)?;
                    }
                    Event::Cancel | Event::Resize => return Ok(false),
                    _ => {}
                }
            }
            if item.try_publish(self.tab.hwnd)? {
                return Ok(true);
            }

            self.tab.tick()?;
            let wait = self
                .tab
                .motion_wait(item.next_try.saturating_duration_since(Instant::now()));
            if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                self.quit = true;
                return Ok(false);
            }
            if self.engine.system_events_seen() != self.epoch || !safety::on_input_desktop() {
                return Ok(false);
            }
        }
    }
}
