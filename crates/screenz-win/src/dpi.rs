use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
};

use crate::WinError;

/// Enables Per-Monitor DPI Awareness V2 so all Win32 and DXGI coordinates use physical pixels.
/// Must be called before creating any window or querying monitor geometry.
pub fn enable_per_monitor_dpi_v2() -> Result<(), WinError> {
    // SAFETY: `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` is a predefined OS constant handle.
    let result =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if result.is_ok() {
        return Ok(());
    }
    // If DPI awareness was already locked in by a manifest or earlier call, verify it is V2.
    // SAFETY: Thread DPI context query has no pointer or lifetime preconditions.
    let current = unsafe { GetThreadDpiAwarenessContext() };
    // SAFETY: Both arguments are valid DPI_AWARENESS_CONTEXT handles.
    let is_v2 = unsafe {
        AreDpiAwarenessContextsEqual(current, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool()
    };
    if is_v2 {
        Ok(())
    } else {
        Err(WinError::windows(
            "SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)",
            result.unwrap_err(),
        ))
    }
}
