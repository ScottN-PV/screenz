//! Windows capture for Screenz: Desktop Duplication, Direct3D 11 and the overlay windows,
//! driven from one thread through [`CaptureEngine`].

mod backend;
pub mod clock;
mod core;
pub(crate) mod d3d11;
mod d3d_backend;
pub mod dpi;
pub mod duplication;
mod engine;
pub mod error;
pub mod gdi;
pub mod monitor;
pub mod ocr;
mod overlay;
pub mod policy;
mod pump;
mod static_assert;
mod system_events;
pub mod uia;
/// Windows.Graphics.Capture, kept apart from the engine. An open session of it makes the
/// compositor draw the cursor into Desktop Duplication frames, so nothing in the engine opens one.
pub mod wgc;

pub use clock::QpcClock;
pub use core::{
    CaptureEvent, CaptureId, CaptureStatus, DisplaySummary, EngineConfig, FrozenFrameInfo,
    MAX_REFRESH_ACQUIRES, PrewarmOutcome, ReadbackStatus, ReadbackTiming, SessionPolicy,
    SystemEvent, TickStep, TriggerOutcome,
};
pub use d3d11::{RegionPixels, enable_dark_title_bar, exclude_window_from_capture};
pub use dpi::enable_per_monitor_dpi_v2;
pub use duplication::{DuplicateMethod, FrameInfo};
pub use engine::{CaptureEngine, GpuMarker, PresentOutcome, RegionStream};
pub use error::WinError;
pub use gdi::GdiMonitorCapture;
pub use monitor::{AdapterLuid, DisplayRotation, MonitorInfo, cursor_position, enumerate_monitors};
pub use overlay::{
    OverlayConfig, OverlayDisplayTiming, OverlayId, OverlayInput, OverlayInputKind, OverlayReveal,
    OverlayScene, OverlaySurface,
};
pub use pump::{EngineCallTiming, MessagePump, PumpStatus};
pub use wgc::{WgcBorderStatus, WgcCapture, WgcFrame};
