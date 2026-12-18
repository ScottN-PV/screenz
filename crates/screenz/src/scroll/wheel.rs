use screenz_stitch::Direction;
use std::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    System::SystemInformation::GetTickCount,
    UI::{
        Input::{
            KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT},
            *,
        },
        WindowsAndMessaging::{
            GetMessageTime, RI_MOUSE_BUTTON_1_DOWN, RI_MOUSE_BUTTON_2_DOWN, RI_MOUSE_BUTTON_3_DOWN,
            RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_HWHEEL, RI_MOUSE_WHEEL,
        },
    },
};

const RECENT_MS: u32 = 250;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static AUTO_DEVICES: AtomicBool = AtomicBool::new(false);
pub(super) const OUR_WHEEL: u32 = 0x53435a57;
#[derive(Default)]
pub(super) struct Wheel {
    last: Cell<Option<(u32, bool)>>,
    up: Cell<Option<u32>>,
    down: Cell<Option<u32>>,
}
impl Wheel {
    fn record(&self, time: u32, delta: i16, modified: bool) {
        if modified || delta == 0 {
            return;
        }
        if let Some((then, positive)) = self.last.replace(Some((time, delta > 0)))
            && positive != (delta > 0)
            && time.wrapping_sub(then) > RECENT_MS
        {
            return;
        }
        // Even a fraction of one detent carries a sign.
        if delta > 0 { &self.up } else { &self.down }.set(Some(time));
    }
    fn recent(&self, now: u32) -> Option<Direction> {
        let recent = |t: Option<u32>| t.is_some_and(|then| now.wrapping_sub(then) <= RECENT_MS);
        match (recent(self.up.get()), recent(self.down.get())) {
            (true, false) => Some(Direction::Up),
            (false, true) => Some(Direction::Down),
            _ => None,
        }
    }
    pub(super) fn direction(&self) -> Option<Direction> {
        self.recent(unsafe { GetTickCount() })
    }
    pub(super) fn receive(&self, lp: LPARAM) -> bool {
        let mut data = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        unsafe {
            // Inspect only the device type for keyboard activity. No key data is read.
            {
                let mut header = RAWINPUTHEADER::default();
                let mut n = size_of::<RAWINPUTHEADER>() as u32;
                let bytes = GetRawInputData(
                    HRAWINPUT(lp.0 as _),
                    RID_HEADER,
                    Some((&raw mut header).cast()),
                    &mut n,
                    size_of::<RAWINPUTHEADER>() as u32,
                );
                if bytes != size_of::<RAWINPUTHEADER>() as u32 || header.dwType != RIM_TYPEMOUSE.0 {
                    return true;
                }
            }
            let n = GetRawInputData(
                HRAWINPUT(lp.0 as _),
                RID_INPUT,
                Some((&raw mut data).cast()),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            );
            if n != size_of::<RAWINPUT>() as u32 || data.header.dwType != RIM_TYPEMOUSE.0 {
                return true;
            }
            if data.data.mouse.ulExtraInformation == OUR_WHEEL && data.header.hDevice.is_invalid() {
                return false;
            }
            let buttons = data.data.mouse.Anonymous.Anonymous;
            if u32::from(buttons.usButtonFlags) & RI_MOUSE_WHEEL != 0 {
                let modified = GetAsyncKeyState(VK_SHIFT.0.into()) < 0
                    || GetAsyncKeyState(VK_CONTROL.0.into()) < 0;
                self.record(
                    GetMessageTime() as u32,
                    buttons.usButtonData as i16,
                    modified,
                );
            }
            mouse_interrupts(u32::from(buttons.usButtonFlags))
        }
    }
}

fn mouse_interrupts(flags: u32) -> bool {
    flags
        & (RI_MOUSE_WHEEL
            | RI_MOUSE_HWHEEL
            | RI_MOUSE_BUTTON_1_DOWN
            | RI_MOUSE_BUTTON_2_DOWN
            | RI_MOUSE_BUTTON_3_DOWN
            | RI_MOUSE_BUTTON_4_DOWN
            | RI_MOUSE_BUTTON_5_DOWN)
        != 0
}
#[test]
fn wheel_and_button_down_pause_but_pointer_motion_does_not() {
    for flag in [
        RI_MOUSE_WHEEL,
        RI_MOUSE_HWHEEL,
        RI_MOUSE_BUTTON_1_DOWN,
        RI_MOUSE_BUTTON_2_DOWN,
        RI_MOUSE_BUTTON_3_DOWN,
        RI_MOUSE_BUTTON_4_DOWN,
        RI_MOUSE_BUTTON_5_DOWN,
    ] {
        assert!(mouse_interrupts(flag));
    }
    assert!(!mouse_interrupts(0));
    assert!(!mouse_interrupts(
        windows::Win32::UI::WindowsAndMessaging::RI_MOUSE_BUTTON_1_UP
    ));
}

fn register(hwnd: HWND, usage: u16, flags: RAWINPUTDEVICE_FLAGS) -> windows::core::Result<()> {
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
}
pub(super) struct Sink;
impl Sink {
    pub(super) fn start(hwnd: HWND) -> Self {
        match register(hwnd, 2, RIDEV_INPUTSINK) {
            Ok(()) => ACTIVE.store(true, Ordering::Release),
            Err(e) => crate::log::recovered(format!("wheel registration: {e}")),
        }
        Self
    }
}
// Generic Desktop keyboard, Digitizers pen and touch screen. The receiver
// checks the raw header only. It reads no keys or contact coordinates.
fn register_auto_devices(hwnd: HWND, flags: RAWINPUTDEVICE_FLAGS) -> windows::core::Result<()> {
    let devices = [(1, 6), (13, 2), (13, 4)].map(|(page, usage)| RAWINPUTDEVICE {
        usUsagePage: page,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: hwnd,
    });
    unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) }
}
pub(super) struct Interrupts;
impl Interrupts {
    pub fn start(hwnd: HWND) -> Result<Self, super::auto::Pause> {
        if !ACTIVE.load(Ordering::Acquire) {
            return Err(super::auto::Pause::Unavailable);
        }
        if register_auto_devices(hwnd, RIDEV_INPUTSINK).is_err() {
            let _ = register_auto_devices(HWND::default(), RIDEV_REMOVE);
            return Err(super::auto::Pause::Unavailable);
        }
        AUTO_DEVICES.store(true, Ordering::Release);
        Ok(Self)
    }
}
fn stop_auto_devices() {
    if AUTO_DEVICES.swap(false, Ordering::AcqRel)
        && register_auto_devices(HWND::default(), RIDEV_REMOVE).is_err()
    {
        AUTO_DEVICES.store(true, Ordering::Release);
    }
}
impl Drop for Interrupts {
    fn drop(&mut self) {
        stop_auto_devices();
        if AUTO_DEVICES.load(Ordering::Acquire) {
            stop_auto_devices();
            crate::log::recovered("auto interrupt removal needed retry".into());
        }
    }
}
pub(crate) fn stop() {
    stop_auto_devices();
    if ACTIVE.swap(false, Ordering::AcqRel) && register(HWND::default(), 2, RIDEV_REMOVE).is_err() {
        ACTIVE.store(true, Ordering::Release);
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        stop();
        if ACTIVE.load(Ordering::Acquire) {
            stop();
            crate::log::recovered("wheel unregister needed retry".into());
        }
    }
}

#[cfg(test)]
pub(super) fn check_live_registration(hud: &super::Hud) {
    check_registration(hud.hwnd());
}

#[cfg(test)]
#[test]
fn digitizers_are_scoped_to_auto() {
    use crate::library::layout::Area;
    let window = super::hud::Plane::new(Area::new(0, 0, 20, 20), false, true).unwrap();
    check_registration(window.hwnd);
}

#[cfg(test)]
fn check_registration(hwnd: HWND) {
    let registration = |page, usage| {
        let mut devices = [RAWINPUTDEVICE::default(); 16];
        let mut size = devices.len() as u32;
        let count = unsafe {
            GetRegisteredRawInputDevices(
                Some(devices.as_mut_ptr()),
                &mut size,
                size_of::<RAWINPUTDEVICE>() as u32,
            )
        };
        assert_ne!(count, u32::MAX);
        devices[..count as usize]
            .iter()
            .find(|d| d.usUsagePage == page && d.usUsage == usage)
            .map(|d| (d.dwFlags, d.hwndTarget))
    };
    assert!(registration(1, 2).is_none());
    for explicit_stop in [false, true] {
        let session = Sink::start(hwnd);
        let (flags, target) = registration(1, 2).expect("registered during live scrolling");
        assert_eq!(flags, RIDEV_INPUTSINK);
        assert!(!target.is_invalid());
        assert!(registration(1, 6).is_none());
        let guard = Interrupts::start(hwnd).expect("Auto interrupt guard");
        assert_eq!(registration(1, 6), Some((RIDEV_INPUTSINK, target)));
        for usage in [2, 4] {
            assert_eq!(registration(13, usage), Some((RIDEV_INPUTSINK, target)));
        }
        if explicit_stop {
            stop();
            assert!(registration(1, 2).is_none());
            assert!(registration(1, 6).is_none());
        }
        drop(guard);
        assert_eq!(registration(13, 2), None);
        assert_eq!(registration(13, 4), None);
        assert!(registration(1, 6).is_none());
        drop(session);
        assert!(registration(1, 2).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractions_modifiers_reversals_and_expiry() {
        let w = Wheel::default();
        assert_eq!(w.recent(10), None);
        w.record(u32::MAX - 5, -1, false);
        w.record(1, 120, true);
        w.record(2, 0, false);
        assert_eq!(w.recent(20), Some(Direction::Down));
        w.record(30, 2, false);
        assert_eq!(w.recent(40), None);
        assert_eq!(w.recent(250), Some(Direction::Up));
        assert_eq!(w.recent(281), None);
    }

    #[test]
    fn single_brake_tick_after_expiry_is_neutral() {
        let wheel = Wheel::default();
        wheel.record(0, -120, false);
        wheel.record(251, 12, false);
        assert_eq!(wheel.recent(255), None);
        wheel.record(267, 12, false);
        assert_eq!(wheel.recent(268), Some(Direction::Up));
    }
}
