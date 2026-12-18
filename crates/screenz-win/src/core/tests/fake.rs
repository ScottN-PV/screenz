//! Scripted backend. Tests queue frames and failures, and read counters to prove which
//! operations the state machine ran.

use core::cell::{Cell, RefCell};
use core::ops::Range;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use screenz_core::{Bgra8Image, Rect};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;

use crate::WinError;
use crate::backend::{Acquired, Backend, RawWaitHandle, ReadbackSignal, SessionDesc};
use crate::duplication::FrameInfo;
use crate::monitor::{AdapterLuid, DisplayRotation, MonitorInfo};

pub(crate) const ADAPTER: AdapterLuid = AdapterLuid {
    low_part: 0x1234,
    high_part: 0,
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum FakeFrame {
    PointerOnly,
    /// A desktop image. Every pixel byte of it has this value.
    Image(u8),
    /// A desktop image that stands for this number of composed frames, as Desktop Duplication
    /// reports when it merged several updates.
    Merged(u8, u32),
}

#[derive(Default)]
pub(crate) struct FakeState {
    pub monitors: Vec<MonitorInfo>,
    pub enumerate_fails: bool,
    pub device_create_fails: bool,
    pub lost_devices: HashSet<u64>,
    /// Devices that stopped working without an operation saying so. Only the health check
    /// reports them.
    pub silently_lost_devices: HashSet<u64>,
    /// Displays whose session cannot open. The error stays until the test removes it.
    pub open_errors: HashMap<String, WinError>,
    /// Error for the next acquisition on a display. Consumed when returned.
    pub acquire_errors: HashMap<String, WinError>,
    /// Error for every acquisition on a display, until the test removes it.
    pub lasting_acquire_errors: HashMap<String, WinError>,
    /// Surface size that a new session describes, when it differs from the display bounds.
    pub described_sizes: HashMap<String, (u32, u32)>,
    /// Size of the frames of a display, when it differs from the display bounds.
    pub frame_sizes: HashMap<String, (u32, u32)>,
    pub frames: HashMap<String, VecDeque<FakeFrame>>,
    pub fail_texture_allocs: u32,
    pub fail_staging_allocs: u32,
    pub fail_cpu_allocs: u32,
    /// While true, a queued readback copy does not complete.
    pub hold_readback: bool,
    pub next_device_id: u64,

    pub enumerations: u32,
    pub device_creates: u32,
    pub open_attempts: HashMap<String, u32>,
    pub acquires: HashMap<String, u32>,
    pub buffer_allocs: u32,
    pub readbacks_queued: u32,
    pub maps: u32,
    pub unmaps: u32,
}

impl FakeState {
    pub fn heavy_operations(&self) -> u32 {
        self.enumerations
            + self.device_creates
            + self.open_attempts.values().sum::<u32>()
            + self.buffer_allocs
    }
}

pub(crate) fn monitor(index: usize, name: &str, bounds: Rect) -> MonitorInfo {
    MonitorInfo {
        index,
        adapter_index: 0,
        output_index: index as u32,
        adapter_luid: ADAPTER,
        adapter_name: "Fake adapter".to_string(),
        device_name: name.to_string(),
        hmonitor_raw: 0,
        bounds,
        rotation: DisplayRotation::Identity,
        is_primary: index == 0,
        refresh_hz: 60,
    }
}

pub(crate) struct FakeDevice {
    pub id: u64,
}

pub(crate) struct FakeSession {
    name: String,
}

pub(crate) struct FakeTexture {
    content: Cell<u8>,
    size: (u32, u32),
}

pub(crate) struct FakeStaging {
    content: Cell<u8>,
    mapped: Cell<bool>,
}

pub(crate) struct FakeMapping {
    content: u8,
}

pub(crate) struct FakeBackend {
    pub state: Rc<RefCell<FakeState>>,
}

fn device_removed() -> WinError {
    WinError::DeviceRemoved(windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED))
}

impl FakeBackend {
    fn check_device(&self, device: &FakeDevice) -> Result<(), WinError> {
        if self.state.borrow().lost_devices.contains(&device.id) {
            Err(device_removed())
        } else {
            Ok(())
        }
    }
}

fn consume_failure(counter: &mut u32) -> bool {
    if *counter > 0 {
        *counter -= 1;
        true
    } else {
        false
    }
}

impl Backend for FakeBackend {
    type Device = FakeDevice;
    type Session = FakeSession;
    type Texture = FakeTexture;
    type Staging = FakeStaging;
    type Mapping = FakeMapping;

    fn enumerate_displays(&mut self) -> Result<Vec<MonitorInfo>, WinError> {
        let mut state = self.state.borrow_mut();
        state.enumerations += 1;
        if state.enumerate_fails {
            return Err(WinError::Unsupported("scripted enumeration failure"));
        }
        Ok(state.monitors.clone())
    }

    fn create_device(&mut self, _adapter: AdapterLuid) -> Result<FakeDevice, WinError> {
        let mut state = self.state.borrow_mut();
        state.device_creates += 1;
        if state.device_create_fails {
            return Err(WinError::Unsupported("scripted device creation failure"));
        }
        state.next_device_id += 1;
        Ok(FakeDevice {
            id: state.next_device_id,
        })
    }

    fn device_health(&mut self, device: &FakeDevice) -> Result<(), WinError> {
        if self
            .state
            .borrow()
            .silently_lost_devices
            .contains(&device.id)
        {
            return Err(device_removed());
        }
        self.check_device(device)
    }

    fn open_session(
        &mut self,
        device: &FakeDevice,
        device_name: &str,
    ) -> Result<(FakeSession, SessionDesc), WinError> {
        let mut state = self.state.borrow_mut();
        *state
            .open_attempts
            .entry(device_name.to_string())
            .or_default() += 1;
        if state.lost_devices.contains(&device.id) {
            return Err(device_removed());
        }
        if let Some(err) = state.open_errors.get(device_name) {
            return Err(err.clone());
        }
        let monitor = state
            .monitors
            .iter()
            .find(|m| m.device_name == device_name)
            .ok_or_else(|| WinError::OutputNotFound {
                device_name: device_name.to_string(),
            })?;
        Ok((
            FakeSession {
                name: device_name.to_string(),
            },
            SessionDesc {
                bounds: monitor.bounds,
                surface_size: state
                    .described_sizes
                    .get(device_name)
                    .copied()
                    .unwrap_or((monitor.bounds.width, monitor.bounds.height)),
                rotation: monitor.rotation,
            },
        ))
    }

    fn create_texture(
        &mut self,
        device: &FakeDevice,
        size: (u32, u32),
    ) -> Result<FakeTexture, WinError> {
        self.check_device(device)?;
        let mut state = self.state.borrow_mut();
        state.buffer_allocs += 1;
        if consume_failure(&mut state.fail_texture_allocs) {
            return Err(WinError::Unsupported("scripted texture allocation failure"));
        }
        Ok(FakeTexture {
            content: Cell::new(0),
            size,
        })
    }

    fn create_staging(
        &mut self,
        device: &FakeDevice,
        _size: (u32, u32),
    ) -> Result<FakeStaging, WinError> {
        self.check_device(device)?;
        if consume_failure(&mut self.state.borrow_mut().fail_staging_allocs) {
            return Err(WinError::Unsupported("scripted staging allocation failure"));
        }
        Ok(FakeStaging {
            content: Cell::new(0),
            mapped: Cell::new(false),
        })
    }

    fn alloc_cpu_image(&mut self, size: (u32, u32)) -> Result<Bgra8Image, WinError> {
        if consume_failure(&mut self.state.borrow_mut().fail_cpu_allocs) {
            return Err(WinError::Unsupported("scripted CPU allocation failure"));
        }
        Ok(Bgra8Image::new_zeroed(size.0, size.1)?)
    }

    fn acquire(
        &mut self,
        device: &FakeDevice,
        session: &mut FakeSession,
        dst: &FakeTexture,
    ) -> Result<Acquired, WinError> {
        let mut state = self.state.borrow_mut();
        *state.acquires.entry(session.name.clone()).or_default() += 1;
        if state.lost_devices.contains(&device.id) {
            return Err(device_removed());
        }
        if let Some(err) = state.acquire_errors.remove(&session.name) {
            return Err(err);
        }
        if let Some(err) = state.lasting_acquire_errors.get(&session.name) {
            return Err(err.clone());
        }
        let frame = state
            .frames
            .get_mut(&session.name)
            .and_then(VecDeque::pop_front);
        let (content, accumulated_frames) = match frame {
            None => return Ok(Acquired::NoFrame),
            Some(FakeFrame::PointerOnly) => return Ok(Acquired::PointerOnly),
            Some(FakeFrame::Image(content)) => (content, 1),
            Some(FakeFrame::Merged(content, frames)) => (content, frames),
        };
        let frame_size = state.frame_sizes.get(&session.name).copied().or_else(|| {
            state
                .monitors
                .iter()
                .find(|m| m.device_name == session.name)
                .map(|m| (m.bounds.width, m.bounds.height))
        });
        if frame_size != Some(dst.size) {
            return Ok(Acquired::SizeMismatch {
                frame_size: frame_size.unwrap_or_default(),
            });
        }
        dst.content.set(content);
        Ok(Acquired::Image(FrameInfo {
            last_present_time: i64::from(content) + 1,
            last_mouse_update_time: 0,
            accumulated_frames,
            total_metadata_bytes: 0,
            rects_coalesced: false,
            protected_content_masked_out: false,
            pointer_visible: false,
            pointer_position: (0, 0),
        }))
    }

    fn flush(&mut self, _device: &FakeDevice) {}

    fn queue_readback(
        &mut self,
        device: &FakeDevice,
        src: &FakeTexture,
        staging: &FakeStaging,
    ) -> Result<ReadbackSignal, WinError> {
        self.check_device(device)?;
        self.state.borrow_mut().readbacks_queued += 1;
        staging.content.set(src.content.get());
        Ok(ReadbackSignal { fence_value: None })
    }

    fn readback_complete(
        &mut self,
        device: &FakeDevice,
        _signal: &ReadbackSignal,
    ) -> Result<bool, WinError> {
        self.check_device(device)?;
        Ok(!self.state.borrow().hold_readback)
    }

    fn readback_wait_handle(
        &self,
        _device: &FakeDevice,
        _signal: &ReadbackSignal,
    ) -> Option<RawWaitHandle> {
        None
    }

    fn map_staging(
        &mut self,
        device: &FakeDevice,
        staging: &FakeStaging,
    ) -> Result<Option<FakeMapping>, WinError> {
        self.check_device(device)?;
        assert!(!staging.mapped.get(), "staging surface mapped twice");
        staging.mapped.set(true);
        self.state.borrow_mut().maps += 1;
        Ok(Some(FakeMapping {
            content: staging.content.get(),
        }))
    }

    unsafe fn copy_mapped_rows(
        &mut self,
        mapping: &FakeMapping,
        rows: Range<u32>,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError> {
        let stride = dst.stride() as usize;
        let start = (rows.start as usize) * stride;
        let end = (rows.end as usize) * stride;
        dst.pixels_mut()[start..end].fill(mapping.content);
        Ok(())
    }

    fn unmap_staging(&mut self, _device: &FakeDevice, staging: &FakeStaging) {
        assert!(staging.mapped.get(), "unmap without a map");
        staging.mapped.set(false);
        self.state.borrow_mut().unmaps += 1;
    }
}
