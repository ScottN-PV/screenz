//! The tab can miss a button-up outside its bounds because it does not activate.
//! Observe button transitions only for this press. A second press in another
//! window must never resume polling for the first one.
use super::*;
use windows::Win32::{System::SystemInformation::GetTickCount, UI::Input::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    Messages,
    Poll(VIRTUAL_KEY),
    Released(VIRTUAL_KEY),
    Interrupted,
}

fn primary(swapped: bool) -> VIRTUAL_KEY {
    if swapped { VK_RBUTTON } else { VK_LBUTTON }
}

fn fresh(now: u32, sent: u32, last_input: impl FnOnce() -> Option<u32>) -> bool {
    // If dispatch stalled before we could observe transitions, only trust
    // a delayed press when no other input has occurred since that press.
    now.wrapping_sub(sent) <= 100 || last_input() == Some(sent)
}

impl Hold {
    fn observe(self, flags: u32) -> Self {
        let (Self::Poll(key) | Self::Released(key)) = self else {
            return self;
        };
        let (press, release) = if key == VK_RBUTTON {
            (RI_MOUSE_BUTTON_2_DOWN, RI_MOUSE_BUTTON_2_UP)
        } else {
            (RI_MOUSE_BUTTON_1_DOWN, RI_MOUSE_BUTTON_1_UP)
        };
        if flags & press != 0 {
            Self::Interrupted
        } else if flags & release != 0 {
            Self::Released(key)
        } else {
            self
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Tick {
    Wait,
    Follow(Point),
    Finish,
}

fn sample(
    hold: Option<Hold>,
    pending: impl Fn() -> bool,
    down: impl Fn() -> bool,
    cursor: impl FnOnce() -> Option<Point>,
) -> Tick {
    if pending() {
        return Tick::Wait;
    }
    if matches!(hold, None | Some(Hold::Released(_) | Hold::Interrupted)) || !down() {
        return Tick::Finish;
    }
    if matches!(hold, Some(Hold::Messages)) {
        return Tick::Wait;
    }
    let point = cursor();
    if pending() {
        Tick::Wait
    } else if !down() {
        Tick::Finish
    } else {
        point.map_or(Tick::Wait, Tick::Follow)
    }
}

fn monitor(hwnd: HWND, flags: RAWINPUTDEVICE_FLAGS) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: flags,
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

fn release(hwnd: HWND, hold: Hold) {
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    if hold != Hold::Messages
        && !monitor(HWND::default(), RIDEV_REMOVE)
        && !monitor(HWND::default(), RIDEV_REMOVE)
    {
        crate::log::recovered("tab mouse unregister failed".into());
    }
}

#[derive(Default)]
pub(super) struct Grip(Cell<Option<Hold>>);

impl Grip {
    pub(super) fn route(&self, hwnd: HWND, event: Event) -> Option<Event> {
        self.dispatch(
            event,
            || unsafe {
                let sent = GetMessageTime() as u32;
                if !fresh(GetTickCount(), sent, || {
                    let mut info = LASTINPUTINFO {
                        cbSize: size_of::<LASTINPUTINFO>() as u32,
                        ..Default::default()
                    };
                    GetLastInputInfo(&mut info).as_bool().then_some(info.dwTime)
                }) {
                    return None;
                }
                SetCapture(hwnd);
                let key = primary(GetSystemMetrics(SM_SWAPBUTTON) != 0);
                Some(if monitor(hwnd, RIDEV_INPUTSINK) {
                    Hold::Poll(key)
                } else {
                    Hold::Messages
                })
            },
            |hold| release(hwnd, hold),
        )
    }

    fn dispatch(
        &self,
        event: Event,
        capture: impl FnOnce() -> Option<Hold>,
        release: impl FnOnce(Hold),
    ) -> Option<Event> {
        match event {
            Event::Grip(_) => {
                if let Some(older) = self.0.take() {
                    release(older);
                }
                self.0.set(Some(capture()?));
            }
            Event::Drag(_) if !matches!(self.0.get(), Some(Hold::Poll(_) | Hold::Messages)) => {
                return None;
            }
            Event::EndDrag(_) => {
                // Clear ownership first. ReleaseCapture synchronously sends WM_CAPTURECHANGED.
                let hold = self.0.take()?;
                release(hold);
                if hold == Hold::Interrupted {
                    return Some(Event::EndDrag(None));
                }
            }
            _ => {}
        }
        Some(event)
    }

    pub(super) fn raw(&self, lp: LPARAM) {
        let Some(hold @ (Hold::Poll(_) | Hold::Released(_))) = self.0.get() else {
            return;
        };
        let mut data = RAWINPUT::default();
        let mut len = size_of::<RAWINPUT>() as u32;
        unsafe {
            let bytes = GetRawInputData(
                HRAWINPUT(lp.0 as _),
                RID_INPUT,
                Some((&raw mut data).cast()),
                &mut len,
                size_of::<RAWINPUTHEADER>() as u32,
            );
            if bytes == size_of::<RAWINPUT>() as u32 && data.header.dwType == RIM_TYPEMOUSE.0 {
                self.0.set(Some(
                    hold.observe(data.data.mouse.Anonymous.Anonymous.usButtonFlags.into()),
                ));
            } else {
                self.0.set(Some(Hold::Interrupted));
            }
        }
    }

    pub(super) fn end(&self, hwnd: HWND) {
        if let Some(hold) = self.0.take() {
            release(hwnd, hold);
        }
    }

    pub(super) fn tick(&self, hwnd: HWND) -> Tick {
        let hold = self.0.get();
        let key = match hold {
            Some(Hold::Poll(key)) => key,
            _ => primary(unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0),
        };
        let pending = || unsafe {
            (GetQueueStatus(QS_MOUSEBUTTON | QS_RAWINPUT) >> 16) != 0
                || PeekMessageW(
                    &mut MSG::default(),
                    Some(hwnd),
                    WM_LBUTTONUP,
                    WM_LBUTTONUP,
                    PM_NOREMOVE,
                )
                .as_bool()
                || self.0.get() != hold
        };
        sample(
            hold,
            pending,
            || unsafe { GetAsyncKeyState(key.0.into()) < 0 },
            cursor_position,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_without_moves_follows_cursor_until_release() {
        let held = Some(Hold::Poll(VK_LBUTTON));
        let p = (901, 602);
        assert_eq!(sample(held, || false, || true, || Some(p)), Tick::Follow(p));
        assert_eq!(sample(held, || false, || false, || panic!()), Tick::Finish);
        assert_eq!(sample(held, || true, || true, || panic!()), Tick::Wait);
        let queued = Cell::new(false);
        assert_eq!(
            sample(
                held,
                || queued.get(),
                || true,
                || {
                    queued.set(true);
                    Some(p)
                }
            ),
            Tick::Wait
        );
    }

    #[test]
    fn late_click_and_second_press_elsewhere_cannot_restart_a_drag() {
        assert!(!fresh(600, 100, || Some(580)));
        assert!(fresh(600, 100, || Some(100)));
        assert!(fresh(5, u32::MAX - 10, || panic!()));
        let hold = Hold::Poll(primary(false));
        let grip = Grip(Cell::new(Some(
            hold.observe(RI_MOUSE_BUTTON_1_UP)
                .observe(RI_MOUSE_BUTTON_1_DOWN),
        )));
        assert!(
            grip.dispatch(Event::Drag((300, 400)), || panic!(), |_| panic!())
                .is_none()
        );
        assert!(matches!(
            grip.dispatch(Event::EndDrag(Some((300, 400))), || panic!(), |_| {}),
            Some(Event::EndDrag(None))
        ));
        for next in [
            hold.observe(RI_MOUSE_BUTTON_1_UP)
                .observe(RI_MOUSE_BUTTON_1_DOWN),
            hold.observe(RI_MOUSE_BUTTON_1_DOWN),
        ] {
            assert_eq!(
                sample(Some(next), || false, || true, || panic!()),
                Tick::Finish
            );
        }
    }

    #[test]
    fn capture_before_queue_and_only_one_end_per_press() {
        for end in [None, Some((900, 800))] {
            let grip = Grip::default();
            let held = Cell::new(false);
            let mut queue = VecDeque::new();
            let acquire = || {
                held.set(true);
                Some(Hold::Poll(VK_LBUTTON))
            };
            let release = |_| {
                assert!(held.replace(false));
                assert!(
                    grip.dispatch(Event::EndDrag(None), || panic!(), |_| panic!())
                        .is_none()
                );
            };
            let press = grip
                .dispatch(Event::Grip((80, 12)), acquire, release)
                .unwrap();
            assert!(held.get());
            queue.push_back(press);
            queue.push_back(
                grip.dispatch(Event::Drag((810, 720)), acquire, release)
                    .unwrap(),
            );
            queue.push_back(
                grip.dispatch(Event::EndDrag(end), acquire, release)
                    .unwrap(),
            );
            assert!(!held.get());
            assert!(
                grip.dispatch(Event::Drag((10, 10)), acquire, release)
                    .is_none()
            );
            assert!(matches!(queue.pop_front(), Some(Event::Grip((80, 12)))));
            assert!(matches!(queue.pop_front(), Some(Event::Drag((810, 720)))));
            assert!(matches!(queue.pop_front(),Some(Event::EndDrag(point)) if point==end));
            assert!(queue.is_empty());
        }
    }

    #[test]
    fn swapped_primary_uses_physical_right() {
        assert_eq!(primary(false), VK_LBUTTON);
        assert_eq!(primary(true), VK_RBUTTON);
        let held = Hold::Poll(primary(true));
        assert_eq!(held.observe(RI_MOUSE_BUTTON_1_UP), held);
        assert_eq!(
            held.observe(RI_MOUSE_BUTTON_2_UP),
            Hold::Released(VK_RBUTTON)
        );
    }
}
