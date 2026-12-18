use core::fmt;

use screenz_core::ImageError;

use crate::AdapterLuid;
use crate::core::CaptureId;

/// Errors raised by Windows capture, D3D11, DXGI, and Win32 operations.
#[derive(Debug, Clone)]
pub enum WinError {
    Timeout,
    AccessLost,
    ModeChangeInProgress,
    SessionDisconnected,
    NotCurrentlyAvailable,
    DeviceRemoved(windows::core::Error),
    OutputNotFound {
        device_name: String,
    },
    NoValidFrame,
    CaptureEnded(CaptureId),
    CaptureReplaced(CaptureId),
    CaptureInvalidated {
        id: CaptureId,
        reason: String,
    },
    CaptureFailed {
        id: CaptureId,
        reason: String,
    },
    UnknownCapture(CaptureId),
    /// The capture waits for the first image of its display and has no frozen frame yet.
    CapturePending(CaptureId),
    /// The CPU copy of the frozen frame is not complete yet.
    ReadbackNotReady(CaptureId),
    /// A device loss took the frozen GPU texture of the capture.
    FrozenTextureLost(CaptureId),
    UnknownOverlay(u32),
    /// The overlay has no swap chain at the moment, because its device was replaced. The engine
    /// builds a new one on its next ticks.
    OverlayNotReady(u32),
    /// The overlay belongs to a device that no longer exists, or to another adapter than the
    /// capture.
    OverlayDeviceMismatch {
        overlay: AdapterLuid,
        capture: AdapterLuid,
    },
    InvalidTexture(&'static str),
    Unsupported(&'static str),
    Image(ImageError),
    Windows {
        context: &'static str,
        source: windows::core::Error,
    },
}

impl WinError {
    pub fn windows(context: &'static str, source: windows::core::Error) -> Self {
        Self::Windows { context, source }
    }

    /// True when the D3D11 device itself was lost and must be rebuilt together with all textures.
    pub const fn is_device_loss(&self) -> bool {
        matches!(self, Self::DeviceRemoved(_))
    }

    /// True when a Desktop Duplication session is no longer valid and must be recreated.
    pub const fn needs_session_recreate(&self) -> bool {
        matches!(
            self,
            Self::AccessLost
                | Self::ModeChangeInProgress
                | Self::SessionDisconnected
                | Self::NotCurrentlyAvailable
                | Self::DeviceRemoved(_)
        )
    }
}

impl fmt::Display for WinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "capture timed out"),
            Self::AccessLost => write!(f, "DXGI desktop duplication access lost"),
            Self::ModeChangeInProgress => write!(f, "display mode change in progress"),
            Self::SessionDisconnected => write!(f, "DXGI desktop session disconnected"),
            Self::NotCurrentlyAvailable => {
                write!(f, "DXGI desktop duplication not currently available")
            }
            Self::DeviceRemoved(err) => write!(f, "D3D11 device removed or reset: {err}"),
            Self::OutputNotFound { device_name } => {
                write!(f, "DXGI output not found for device '{device_name}'")
            }
            Self::NoValidFrame => write!(f, "session has no valid desktop image yet"),
            Self::CaptureEnded(id) => write!(f, "capture {id} has already ended"),
            Self::CaptureReplaced(id) => write!(f, "capture {id} was replaced by a newer trigger"),
            Self::CaptureInvalidated { id, reason } => {
                write!(f, "capture {id} was invalidated: {reason}")
            }
            Self::CaptureFailed { id, reason } => {
                write!(f, "capture {id} failed: {reason}")
            }
            Self::UnknownCapture(id) => write!(f, "unknown capture {id}"),
            Self::CapturePending(id) => write!(f, "capture {id} has no frozen frame yet"),
            Self::ReadbackNotReady(id) => write!(f, "readback of capture {id} is not complete"),
            Self::FrozenTextureLost(id) => {
                write!(
                    f,
                    "the frozen GPU texture of capture {id} was lost with its device"
                )
            }
            Self::UnknownOverlay(id) => write!(f, "overlay {id} does not exist"),
            Self::OverlayNotReady(id) => {
                write!(
                    f,
                    "overlay {id} has no swap chain until the engine rebuilds it"
                )
            }
            Self::OverlayDeviceMismatch { overlay, capture } => write!(
                f,
                "overlay device on adapter {:08x}:{:08x} cannot draw a capture on adapter {:08x}:{:08x}",
                overlay.high_part, overlay.low_part, capture.high_part, capture.low_part
            ),
            Self::InvalidTexture(msg) => write!(f, "invalid D3D11 texture: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported operation: {msg}"),
            Self::Image(err) => write!(f, "image error: {err}"),
            Self::Windows { context, source } => write!(f, "{context}: {source}"),
        }
    }
}

impl std::error::Error for WinError {}

impl From<ImageError> for WinError {
    fn from(value: ImageError) -> Self {
        Self::Image(value)
    }
}
