//! Read-only Windows UI Automation (`CUIAutomation8` / `IUIAutomation2`) and automatic
//! local Windows OCR fallback for agent text extraction.
//!
//! All UIA calls run on a dedicated COM multithreaded apartment (MTA) worker thread with
//! `AutoSetFocus` disabled, bounded COM timeouts, a wall-clock watchdog, and a strict
//! property-only cache allowlist (plus bounded read-only `IUIAutomationTextPattern`).
//! OCR runs on a separate MTA worker thread so a wedged UIA provider never blocks OCR.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use screenz_core::{
    Bgra8Image,
    agent_text::{
        CaptureGeometry, ControlType, DEFAULT_MAX_CHILDREN_PER_CONTAINER,
        DEFAULT_MAX_DOCUMENT_TEXT_CHARS, DEFAULT_MAX_NAME_CHARS, DEFAULT_MAX_VALUE_CHARS,
        DEFAULT_MAX_VISITED_NODES, ExpandCollapseState, FormatCaps, FormattedText, NodeState,
        RAW_DOC_SCAN_MARGIN_CHARS, RAW_FIELD_SCAN_MARGIN_CHARS, RangeValue, ScreenRect, ScrollInfo,
        TextFormat, TextSnapshot, TextSource, ToggleState, TruncationReason, UiNode,
        format_ocr_document_with_format, format_snapshot, format_snapshot_with_format,
        is_unicode_format_char, ocr_document_to_snapshot, raw_container_more_items_note,
    },
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, HWND, LPARAM, RECT},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_ELEVATION,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevation, TokenIntegrityLevel,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            },
            Variant::{
                VARIANT, VT_BOOL, VT_BSTR, VT_I2, VT_I4, VT_INT, VT_R4, VT_R8, VT_UI4, VT_UINT,
            },
        },
        UI::{
            Accessibility::{
                AutomationElementMode_Full, CUIAutomation8, ExpandCollapseState_Collapsed,
                ExpandCollapseState_Expanded, ExpandCollapseState_LeafNode,
                ExpandCollapseState_PartiallyExpanded, IUIAutomation2, IUIAutomationCacheRequest,
                IUIAutomationCondition, IUIAutomationElement, IUIAutomationTextPattern,
                ToggleState_Indeterminate, ToggleState_Off, ToggleState_On, TreeScope,
                TreeScope_Children, TreeScope_Descendants, TreeScope_Element,
                UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
                UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId, UIA_ComboBoxControlTypeId,
                UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
                UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
                UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_GroupControlTypeId,
                UIA_HasKeyboardFocusPropertyId, UIA_HeaderControlTypeId,
                UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
                UIA_IsDialogPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
                UIA_IsPasswordPropertyId, UIA_LegacyIAccessibleStatePropertyId,
                UIA_LegacyIAccessibleValuePropertyId, UIA_ListControlTypeId,
                UIA_ListItemControlTypeId, UIA_LocalizedControlTypePropertyId,
                UIA_MenuBarControlTypeId, UIA_MenuControlTypeId, UIA_MenuItemControlTypeId,
                UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId, UIA_PROPERTY_ID,
                UIA_PaneControlTypeId, UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId,
                UIA_RangeValueMaximumPropertyId, UIA_RangeValueMinimumPropertyId,
                UIA_RangeValueValuePropertyId, UIA_ScrollBarControlTypeId,
                UIA_ScrollHorizontalViewSizePropertyId, UIA_ScrollHorizontallyScrollablePropertyId,
                UIA_ScrollVerticalScrollPercentPropertyId, UIA_ScrollVerticalViewSizePropertyId,
                UIA_ScrollVerticallyScrollablePropertyId, UIA_SelectionItemIsSelectedPropertyId,
                UIA_SeparatorControlTypeId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
                UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId, UIA_TabControlTypeId,
                UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
                UIA_TextPatternId, UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId,
                UIA_ToggleToggleStatePropertyId, UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
                UIA_TreeItemControlTypeId, UIA_ValueIsReadOnlyPropertyId, UIA_ValueValuePropertyId,
                UIA_WindowControlTypeId,
            },
            WindowsAndMessaging::{
                EnumWindows, GA_ROOT, GW_OWNER, GWL_STYLE, GetAncestor, GetClassNameW,
                GetDesktopWindow, GetShellWindow, GetWindow, GetWindowDisplayAffinity,
                GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
                RealGetWindowClassW,
            },
        },
    },
    core::BOOL,
};

use crate::ocr::{OcrAvailability, OcrBudget, RecognizeOutcome, RoMta, StepControl, WinOcrEngine};

/// UIA COM connection timeout in milliseconds.
pub const UIA_CONNECTION_TIMEOUT_MS: u32 = 500;
/// UIA COM transaction timeout in milliseconds.
pub const UIA_TRANSACTION_TIMEOUT_MS: u32 = 1_000;
/// Inner UIA traversal deadline enforced inside the worker thread so a partial tree with
/// `TruncationReason::Timeout` reaches the caller before the outer watchdog fires.
pub const UIA_WALK_TIMEOUT: Duration = Duration::from_millis(1_200);
/// Outer caller watchdog timeout waiting on the UIA worker thread.
pub const UIA_WATCHDOG_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Interactive OCR pixel budget (25 MP).
pub const INTERACTIVE_OCR_MAX_PIXELS: u64 = 25_000_000;
/// Interactive OCR wall-clock tile budget (3 s), checked between tiles.
pub const INTERACTIVE_OCR_MAX_TIME: Duration = Duration::from_secs(3);
/// Outer caller watchdog timeout waiting on the interactive OCR worker thread (5 s).
pub const INTERACTIVE_OCR_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum currently stuck UIA worker threads allowed before UIA text is refused while
/// OCR fallback remains available.
pub const MAX_ABANDONED_UIA_WORKERS: usize = 2;
/// Maximum currently stuck OCR worker threads allowed before interactive OCR is refused.
pub const MAX_ABANDONED_OCR_WORKERS: usize = 2;
/// Maximum direct owned popup windows inspected alongside a target window.
const MAX_OWNED_POPUPS: usize = 8;
/// Maximum raw direct children scanned per container using only cheap cached fields
/// (bounding rectangle, offscreen state, control type, and native HWND scope/protection)
/// before choosing up to `max_children` (500) children with visible children prioritized.
/// Full properties (name, localized type, states, value, range, document text) are read
/// only for the chosen children.
const MAX_RAW_CHILDREN_SCAN: usize = 4_000;
/// Maximum UTF-16 code units decoded for `LocalizedControlType` (only checked for switch/toggle).
const MAX_DECODE_LOCALIZED_UNITS: usize = 128;
/// Maximum UTF-16 code units decoded for UIA/Win32 window class names.
const MAX_DECODE_CLASS_NAME_UNITS: usize = 64;
/// Fallback reason emitted in `auto` mode when a Chromium-family window never exposes web
/// content through UI Automation within the retry budget and OCR runs instead.
pub const BROWSER_CONTENT_NOT_READY_REASON: &str = "browser_content_not_ready";
/// Note emitted in `uia` mode (and if OCR fallback fails in `auto` mode) when a Chromium-family
/// window exposes only browser chrome without web page content.
pub const BROWSER_CONTENT_NOT_READY_NOTE: &str =
    "web page content was not available through UI Automation";
/// Note emitted in `auto` mode when stub-tree OCR fallback yields less text than the UIA tree.
pub const OCR_LESS_TEXT_KEPT_UIA_NOTE: &str =
    "OCR fallback gave less text; UI Automation result kept";
/// Short wait intervals between read-only UIA retries after the first walk wakes a Chromium
/// window's accessibility tree (sum = 1,050 ms, capped by `BROWSER_RETRY_MAX_EXTRA_TIME`).
const BROWSER_RETRY_WAITS: [Duration; 3] = [
    Duration::from_millis(150),
    Duration::from_millis(300),
    Duration::from_millis(600),
];
/// Maximum extra wall-clock budget spent waiting and re-walking a cold Chromium window.
const BROWSER_RETRY_MAX_EXTRA_TIME: Duration = Duration::from_millis(1_200);
/// Minimum remaining budget reserved for a retry walk so we do not sleep past the extra cap.
const BROWSER_RETRY_MIN_WALK_ROOM: Duration = Duration::from_millis(150);
/// Maximum kept (non-format) characters decoded for element `Name`
/// (`DEFAULT_MAX_NAME_CHARS + RAW_FIELD_SCAN_MARGIN_CHARS + 1 = 2,249`).
const MAX_KEPT_NAME_CHARS: usize = DEFAULT_MAX_NAME_CHARS + RAW_FIELD_SCAN_MARGIN_CHARS + 1;
/// Maximum kept (non-format) characters decoded for ordinary `Value` strings
/// (`DEFAULT_MAX_VALUE_CHARS + RAW_FIELD_SCAN_MARGIN_CHARS + 1 = 2,305`).
const MAX_KEPT_VALUE_CHARS: usize = DEFAULT_MAX_VALUE_CHARS + RAW_FIELD_SCAN_MARGIN_CHARS + 1;
/// Maximum kept (non-format) characters decoded for `Document` or multiline `Edit` value strings
/// at default caps (`DEFAULT_MAX_DOCUMENT_TEXT_CHARS + RAW_DOC_SCAN_MARGIN_CHARS + 1 = 16,385`).
const MAX_KEPT_DOC_VALUE_CHARS: usize =
    DEFAULT_MAX_DOCUMENT_TEXT_CHARS + RAW_DOC_SCAN_MARGIN_CHARS + 1;
/// Raw UTF-16 code-unit safety limit scanned per BSTR piece (`1,048,576` units = 2 MiB).
const MAX_RAW_BSTR_UNITS: usize = 1_048_576;
/// UTF-16 code-unit limit passed to `IUIAutomationTextRange::GetText` (`4 * 32,770 = 131,080`).
const TEXT_PATTERN_MAX_UNITS: usize = 4 * (MAX_KEPT_DOC_VALUE_CHARS * 2);
/// HRESULT `COR_E_TIMEOUT` (0x80131505) returned by UIA when connection/transaction timeout expires.
const UIA_E_TIMEOUT_HR: i32 = 0x8013_1505u32 as i32;

/// Win32 edit style bit marking a password input (`ES_PASSWORD`).
const WIN32_ES_PASSWORD: u32 = 0x0020;
/// Win32 edit style bit marking a multiline edit control (`ES_MULTILINE`).
const WIN32_ES_MULTILINE: u32 = 0x0004;
/// MSAA state bit marking a protected/password control (`STATE_SYSTEM_PROTECTED`).
const MSAA_STATE_SYSTEM_PROTECTED: u32 = 0x2000_0000;
/// High mandatory integrity RID (`SECURITY_MANDATORY_HIGH_RID`).
const HIGH_INTEGRITY_RID: u32 = 0x3000;

/// Requested text extraction strategy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode {
    Auto,
    Uia,
    Ocr,
}

impl TextMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Uia => "uia",
            Self::Ocr => "ocr",
        }
    }
}

/// Failure modes for window text extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextExtractError {
    InvalidWindow(String),
    ProtectedWindow(String),
    ElevatedWindow(String),
    Timeout(String),
    UiaUnavailable(String),
    OcrFailed(String),
}

impl TextExtractError {
    /// Short stable machine code describing the failure category (contains no window text).
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidWindow(_) => "invalid_window",
            Self::ProtectedWindow(_) => "protected_window",
            Self::ElevatedWindow(_) => "elevated_target",
            Self::Timeout(_) => "text_timeout",
            Self::UiaUnavailable(_) => "uia_unavailable",
            Self::OcrFailed(_) => "ocr_failed",
        }
    }

    /// Fixed human-readable message for error-note envelopes (contains no window text).
    pub const fn fixed_message(&self) -> &'static str {
        match self {
            Self::InvalidWindow(_) => "target window is no longer available for text extraction",
            Self::ProtectedWindow(_) => "target window is protected against capture",
            Self::ElevatedWindow(_) => {
                "target window is elevated and cannot be read with UI Automation"
            }
            Self::Timeout(_) => "text extraction timed out",
            Self::UiaUnavailable(_) => "UI Automation is unavailable",
            Self::OcrFailed(_) => "local Windows OCR failed",
        }
    }
}

impl fmt::Display for TextExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWindow(msg)
            | Self::ProtectedWindow(msg)
            | Self::ElevatedWindow(msg)
            | Self::Timeout(msg)
            | Self::UiaUnavailable(msg)
            | Self::OcrFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TextExtractError {}

/// Result of pre-flight safety checks on a target window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPrecheck {
    pub elevated: bool,
}

/// Captured full-resolution window image and its physical desktop origin for OCR fallback.
#[derive(Clone, Debug)]
pub struct CapturedPixels {
    pub image: Bgra8Image,
    pub origin: Option<[i32; 2]>,
}

/// Completed text extraction formatted via `screenz_core::agent_text`.
#[derive(Clone, Debug)]
pub struct TextExtraction {
    pub formatted: FormattedText,
    pub geometry: CaptureGeometry,
    pub fallback_reason: Option<String>,
    pub elapsed_ms: u64,
}

impl TextExtraction {
    /// Builds an error-note extraction holding only a fixed error code and message (zero
    /// window text) for callers returning a screenshot alongside a failed text extraction.
    pub fn from_error(err: &TextExtractError, geometry: CaptureGeometry, elapsed_ms: u64) -> Self {
        Self::from_error_with_format(err, geometry, elapsed_ms, TextFormat::Elements)
    }

    /// Builds an error-note extraction in the requested [`TextFormat`].
    pub fn from_error_with_format(
        err: &TextExtractError,
        geometry: CaptureGeometry,
        elapsed_ms: u64,
        format: TextFormat,
    ) -> Self {
        let note = format!("error [{}]: {}", err.code(), err.fixed_message());
        let snap = TextSnapshot::empty(TextSource::None, "", geometry).with_note(note);
        Self {
            formatted: format_snapshot_with_format(&snap, format),
            geometry,
            fallback_reason: Some(err.code().into()),
            elapsed_ms,
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `OwnedHandle` owns a valid Win32 kernel handle returned by
            // `OpenProcess` or `OpenProcessToken` and releases it once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Returns `true` if the HRESULT indicates an access-denied elevation/UIPI boundary.
pub const fn is_access_denied_hresult(hr: i32) -> bool {
    hr == E_ACCESSDENIED.0
}

/// Returns `true` if the HRESULT indicates a UIA connection/transaction timeout (`0x80131505`).
pub const fn is_timeout_hresult(hr: i32) -> bool {
    hr == UIA_E_TIMEOUT_HR
}

fn classify_open_root_hresult(hr: i32) -> TextExtractError {
    if is_access_denied_hresult(hr) {
        return TextExtractError::ElevatedWindow(
            "Target window is elevated and cannot be read with UI Automation from a standard user process.".into(),
        );
    }
    if is_timeout_hresult(hr) {
        return TextExtractError::Timeout(format!(
            "UI Automation timed out while opening the target window (0x{:08x}).",
            hr as u32
        ));
    }
    TextExtractError::UiaUnavailable(format!(
        "UI Automation could not read the target window (0x{:08x}).",
        hr as u32
    ))
}

fn top_level_ancestor(hwnd: HWND) -> HWND {
    // SAFETY: `GetAncestor(hwnd, GA_ROOT)` is read-only and returns the owning top-level window
    // (or `hwnd` itself if `hwnd` is already top-level).
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.0.is_null() { hwnd } else { root }
}

/// Returns `true` when `hwnd` (or its top-level owner window when `hwnd` is a child control)
/// has any non-zero display affinity (`WDA_MONITOR`, `WDA_EXCLUDEFROMCAPTURE`, etc.).
/// Fails closed if the API cannot confirm affinity `0`.
pub fn is_window_protected(hwnd: HWND) -> bool {
    let target = top_level_ancestor(hwnd);
    let mut affinity = 0u32;
    // SAFETY: `GetWindowDisplayAffinity` writes into the valid local `u32` pointer on a
    // top-level window handle.
    match unsafe { GetWindowDisplayAffinity(target, &mut affinity) } {
        Ok(()) => affinity != 0,
        Err(_) => true,
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `DwmGetWindowAttribute` reads `DWMWA_CLOAKED` into the `u32` buffer of exact size.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    }
    .is_ok();
    ok && cloaked != 0
}

fn parse_mandatory_label_high_il(buf: &[usize], ret_len: usize) -> Option<bool> {
    let buf_bytes = buf.len().checked_mul(size_of::<usize>())?;
    if ret_len < size_of::<TOKEN_MANDATORY_LABEL>() || ret_len > buf_bytes {
        return None;
    }
    let buf_start = buf.as_ptr() as usize;
    let buf_end = buf_start.checked_add(ret_len)?;

    // SAFETY: `ret_len >= size_of::<TOKEN_MANDATORY_LABEL>()` and `buf` has pointer alignment;
    // `read_unaligned` copies the struct by value without creating an intermediate reference.
    let label = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
    if label.Label.Sid.is_invalid() {
        return None;
    }

    // Validate that the SID header (8 bytes: Revision + SubAuthorityCount + 6-byte IdentifierAuthority)
    // lies completely inside `buf[..ret_len]` before passing it to Win32 SID helpers.
    const SID_HEADER_BYTES: usize = 8;
    let sid_addr = label.Label.Sid.0 as usize;
    if sid_addr < buf_start || sid_addr.checked_add(SID_HEADER_BYTES)? > buf_end {
        return None;
    }

    // SAFETY: `label.Label.Sid` points inside `buf[..ret_len]` with at least `SID_HEADER_BYTES`.
    let count_ptr = unsafe { GetSidSubAuthorityCount(label.Label.Sid) };
    let count_addr = count_ptr as usize;
    if count_ptr.is_null() || count_addr < buf_start || count_addr.checked_add(1)? > buf_end {
        return None;
    }
    // SAFETY: `count_ptr` is verified inside `buf[..ret_len]`.
    let count = unsafe { *count_ptr };
    if count == 0 {
        return None;
    }

    // Verify all `count` sub-authorities stay inside `buf[..ret_len]`.
    let sid_total_bytes =
        SID_HEADER_BYTES.checked_add(usize::from(count).checked_mul(size_of::<u32>())?)?;
    if sid_addr.checked_add(sid_total_bytes)? > buf_end {
        return None;
    }

    // SAFETY: `count - 1` is in bounds and all sub-authorities were verified inside `buf[..ret_len]`.
    let rid_ptr = unsafe { GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)) };
    let rid_addr = rid_ptr as usize;
    if rid_ptr.is_null()
        || rid_addr < buf_start
        || rid_addr.checked_add(size_of::<u32>())? > buf_end
    {
        return None;
    }
    // SAFETY: `[rid_ptr, rid_ptr + size_of::<u32>())` is verified inside `buf[..ret_len]`.
    let rid = unsafe { std::ptr::read_unaligned(rid_ptr) };
    Some(rid >= HIGH_INTEGRITY_RID)
}

fn token_is_elevated_or_high_il(token: HANDLE) -> Option<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    // SAFETY: `token` is a valid `TOKEN_QUERY` handle and `elevation` has exact `TOKEN_ELEVATION` size.
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    }
    .ok()?;
    if ret_len < size_of::<TOKEN_ELEVATION>() as u32 {
        return None;
    }
    if elevation.TokenIsElevated != 0 {
        return Some(true);
    }

    let mut needed = 0u32;
    // SAFETY: First call queries required buffer size for `TokenIntegrityLevel`.
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed < size_of::<TOKEN_MANDATORY_LABEL>() as u32 || needed > 4096 {
        return None;
    }
    let word_len = (needed as usize).div_ceil(size_of::<usize>());
    let mut buf = vec![0usize; word_len];
    let buf_bytes = buf.len() * size_of::<usize>();
    // SAFETY: `buf` has pointer alignment (`usize`) and at least `needed` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            buf_bytes as u32,
            &mut ret_len,
        )
    }
    .ok()?;
    parse_mandatory_label_high_il(&buf, ret_len as usize)
}

fn current_process_is_elevated() -> bool {
    let mut tok = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns the current-process pseudo-handle and `OpenProcessToken`
    // writes a new `TOKEN_QUERY` handle into `tok`.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) }.is_err() {
        return false;
    }
    let _guard = OwnedHandle(tok);
    // Fail closed: if current elevation cannot be confirmed, treat current process as unelevated.
    token_is_elevated_or_high_il(tok).unwrap_or(false)
}

/// Returns `true` when `hwnd` belongs to an elevated/high-integrity process while the current
/// process is not elevated, or when elevation status cannot be determined (fail closed).
pub fn is_target_process_elevated(hwnd: HWND) -> bool {
    if current_process_is_elevated() {
        return false;
    }
    let mut target_pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` writes the owner PID into `target_pid`.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut target_pid)) };
    if target_pid == 0 {
        return true;
    }
    if target_pid == std::process::id() {
        return false;
    }
    // SAFETY: Requesting strictly `PROCESS_QUERY_LIMITED_INFORMATION` for `target_pid`.
    let Ok(proc_raw) =
        (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, target_pid) })
    else {
        return true;
    };
    let proc_handle = OwnedHandle(proc_raw);
    let mut tok = HANDLE::default();
    // SAFETY: `proc_handle.0` is an open handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
    if unsafe { OpenProcessToken(proc_handle.0, TOKEN_QUERY, &mut tok) }.is_err() {
        return true;
    }
    let _tok_guard = OwnedHandle(tok);
    token_is_elevated_or_high_il(tok).unwrap_or(true)
}

fn check_special_window(hwnd: HWND, desktop: HWND, shell: HWND) -> Result<(), TextExtractError> {
    if !desktop.0.is_null() && hwnd == desktop {
        return Err(TextExtractError::InvalidWindow(
            "Target window cannot be the desktop window.".into(),
        ));
    }
    if !shell.0.is_null() && hwnd == shell {
        return Err(TextExtractError::InvalidWindow(
            "Target window cannot be the shell desktop window.".into(),
        ));
    }
    Ok(())
}

fn check_target_pid(target_pid: u32) -> Result<(), TextExtractError> {
    if target_pid == 0 {
        return Err(TextExtractError::InvalidWindow(
            "Target window has no owning process.".into(),
        ));
    }
    Ok(())
}

/// Runs required pre-flight window checks before any UIA or OCR work:
/// window existence, non-desktop/shell target, valid owning PID, non-minimized state,
/// zero display affinity, and elevation status.
pub fn check_window_preconditions(hwnd: HWND) -> Result<WindowPrecheck, TextExtractError> {
    // SAFETY: `IsWindow` safely validates any HWND value.
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(TextExtractError::InvalidWindow(
            "Target window does not exist.".into(),
        ));
    }
    // SAFETY: `GetDesktopWindow` and `GetShellWindow` are read-only queries.
    let desktop = unsafe { GetDesktopWindow() };
    let shell = unsafe { GetShellWindow() };
    check_special_window(hwnd, desktop, shell)?;

    let mut target_pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` writes the owner PID into `target_pid`.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut target_pid)) };
    check_target_pid(target_pid)?;

    // SAFETY: `hwnd` was validated by `IsWindow`.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Err(TextExtractError::InvalidWindow(
            "Target window is minimized and cannot be read without restoring it.".into(),
        ));
    }
    if is_window_protected(hwnd) {
        return Err(TextExtractError::ProtectedWindow(
            "Target window is protected against screen capture (display affinity is set).".into(),
        ));
    }
    Ok(WindowPrecheck {
        elevated: is_target_process_elevated(hwnd),
    })
}

struct OwnedPopupSearch {
    target_hwnd: HWND,
    target_pid: u32,
    allow_cloaked: bool,
    found: Vec<HWND>,
    skipped: usize,
}

unsafe extern "system" fn enum_owned_popups_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to the live `OwnedPopupSearch` on the stack of `collect_owned_popups`.
    let search = unsafe { &mut *(lparam.0 as *mut OwnedPopupSearch) };
    if hwnd == search.target_hwnd {
        return BOOL(1);
    }
    // Check process ID first so windows belonging to other processes are never inspected.
    let mut pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` writes into the local `u32`.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != search.target_pid {
        return BOOL(1);
    }
    // SAFETY: `GetWindow` queries the direct owner window handle only.
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
    if owner.ok() != Some(search.target_hwnd) {
        return BOOL(1);
    }
    // SAFETY: `IsWindowVisible` is read-only.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    if !search.allow_cloaked && is_window_cloaked(hwnd) {
        return BOOL(1);
    }
    // Skip any owned popup with non-zero display affinity (or indeterminate affinity).
    if is_window_protected(hwnd) {
        return BOOL(1);
    }
    if search.found.len() >= MAX_OWNED_POPUPS {
        search.skipped = search.skipped.saturating_add(1);
        return BOOL(1);
    }
    search.found.push(hwnd);
    BOOL(1)
}

struct OwnedPopups {
    handles: Vec<HWND>,
    skipped: usize,
}

/// Collects direct same-process visible owned popups of `target_hwnd` with zero display affinity.
///
/// For normal visible windows, cloaked popups are excluded. When `target_hwnd` itself is cloaked,
/// cloaked popups directly owned by `target_hwnd` are permitted while still requiring
/// `IsWindowVisible`, same PID, `GW_OWNER == target_hwnd`, and display affinity 0.
fn collect_owned_popups(target_hwnd: HWND) -> OwnedPopups {
    let mut target_pid = 0u32;
    // SAFETY: `GetWindowThreadProcessId` writes into `target_pid`.
    let _ = unsafe { GetWindowThreadProcessId(target_hwnd, Some(&mut target_pid)) };
    if target_pid == 0 {
        return OwnedPopups {
            handles: Vec::new(),
            skipped: 0,
        };
    }
    let mut search = OwnedPopupSearch {
        target_hwnd,
        target_pid,
        allow_cloaked: is_window_cloaked(target_hwnd),
        found: Vec::new(),
        skipped: 0,
    };
    // SAFETY: `enum_owned_popups_cb` uses `search` strictly during the synchronous `EnumWindows` call.
    let _ = unsafe {
        EnumWindows(
            Some(enum_owned_popups_cb),
            LPARAM((&raw mut search) as isize),
        )
    };
    OwnedPopups {
        handles: search.found,
        skipped: search.skipped,
    }
}

/// Cheap cached properties read when scanning a container's raw children (up to
/// `MAX_RAW_CHILDREN_SCAN`) before choosing up to `max_children` children for full
/// name/state/value/range/document extraction.
#[derive(Clone, Debug)]
pub(crate) struct ChildScanProps {
    pub control_type: ControlType,
    pub rect: Option<ScreenRect>,
    pub offscreen: bool,
    pub native_hwnd: usize,
    pub is_protected_window: bool,
}

/// Outcome of decoding a UTF-16 string while dropping Unicode format (`Cf`) characters up to a
/// kept-character bound and a raw UTF-16 code-unit safety cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DecodedField {
    /// Source completed without reaching `max_kept_chars` or hitting the raw unit limit.
    Complete(String),
    /// Reached `max_kept_chars` kept characters; `had_more` is `true` if another non-format
    /// character remained or the raw limit prevented confirming the end of the source.
    ReachedBound { text: String, had_more: bool },
    /// Raw UTF-16 safety limit ended decoding BEFORE `max_kept_chars` was reached while the
    /// source had (or may have had) more units. Callers must emit NO text for this piece and
    /// record upstream truncation so the core never treats a cut piece as complete.
    RawLimitTruncated,
}

/// Pure-Rust representation of the read-only properties cached for one UIA element.
///
/// Splitting property decoding from the tree walk and state mapping lets the walk, caps,
/// password detection/scrubbing, and deadline logic be tested directly on fake trees.
#[derive(Clone, Debug)]
pub(crate) struct RawElementProps {
    pub control_type: ControlType,
    pub class_name: Option<String>,
    pub localized_type: Option<String>,
    pub name: String,
    pub name_raw_truncated: bool,
    pub native_hwnd: usize,
    pub is_protected_window: bool,
    pub enabled: bool,
    pub focused: bool,
    pub offscreen: bool,
    pub uia_is_password: bool,
    pub edit_es_password: bool,
    pub legacy_state: u32,
    pub rect: Option<ScreenRect>,
    pub is_dialog: bool,
    pub read_only: bool,
    pub toggle: Option<ToggleState>,
    pub selected: bool,
    pub expand_collapse: Option<ExpandCollapseState>,
    pub is_multiline_edit: bool,
    pub vertically_scrollable: bool,
    pub vertical_percent: Option<f64>,
    pub vertical_view_size: Option<f64>,
    pub horizontally_scrollable: bool,
    pub horizontal_view_size: Option<f64>,
}

impl Default for RawElementProps {
    fn default() -> Self {
        Self {
            control_type: ControlType::Unknown,
            class_name: None,
            localized_type: None,
            name: String::new(),
            name_raw_truncated: false,
            native_hwnd: 0,
            is_protected_window: false,
            enabled: true,
            focused: false,
            offscreen: false,
            uia_is_password: false,
            edit_es_password: false,
            legacy_state: 0,
            rect: None,
            is_dialog: false,
            read_only: false,
            toggle: None,
            selected: false,
            expand_collapse: None,
            is_multiline_edit: false,
            vertically_scrollable: false,
            vertical_percent: None,
            vertical_view_size: None,
            horizontally_scrollable: false,
            horizontal_view_size: None,
        }
    }
}

pub(crate) struct OpenRoots<E> {
    pub roots: Vec<(E, bool)>,
    pub allowed_popups: HashSet<usize>,
    pub skipped_popups: usize,
    pub unreadable_popups: usize,
}

pub(crate) struct DirectChildren<E> {
    pub elems: Vec<E>,
    pub omitted_raw: usize,
    pub failed_reads: usize,
}

/// Internal read-only element access trait shared by the real COM UIA session and pure-Rust
/// unit-test fake trees.
pub(crate) trait TreeBackend {
    type Elem: Clone;

    /// Returns root entries for the target window and its direct owned popups, the allowed
    /// popup HWND set, and the count of eligible popups skipped past `MAX_OWNED_POPUPS`.
    /// Failure on the primary root returns `Err`.
    fn open_roots(&self, target_hwnd: usize) -> Result<OpenRoots<Self::Elem>, TextExtractError>;

    /// Reads only the cheap cached scan properties (control type, bounding rectangle, offscreen
    /// state, and native HWND scope/protection) used to filter and prioritize container children
    /// before reading full names, states, values, ranges, or document text.
    fn read_scan_props(&self, elem: &Self::Elem) -> ChildScanProps;

    /// Reads the full non-secret metadata, name, and state properties for an admitted `elem`.
    /// When `scan` is `Some`, reuses the cheap fields already read by `read_scan_props`.
    fn read_base_props(&self, elem: &Self::Elem, scan: Option<&ChildScanProps>) -> RawElementProps;

    /// Reads value/range properties for an admitted non-password element. Never called when
    /// any password signal is active or for children dropped by per-container/visited caps.
    /// `doc_max_kept_chars` is `Some(doc_window)` for document-text reads and `None` for
    /// ordinary value reads (`MAX_KEPT_VALUE_CHARS`).
    fn read_value_and_range(
        &self,
        elem: &Self::Elem,
        doc_max_kept_chars: Option<usize>,
    ) -> (Option<DecodedField>, Option<RangeValue>);

    /// Reads bounded read-only document text (`max_kept_chars > 0`) for a non-password `Document`
    /// or multiline `Edit`. Never called when any password signal is active.
    fn read_document_text(&self, elem: &Self::Elem, max_kept_chars: usize) -> Option<DecodedField>;

    /// Read-only descendant search (`FindFirst(TreeScope_Descendants, IsPassword == true)`)
    /// run before emitting any document text for a `Document` or multiline `Edit`.
    /// Returns `Ok(true)` if a password descendant exists, `Ok(false)` if confirmed absent,
    /// or `Err` on failure/timeout (caller fails closed and omits document text).
    fn has_password_descendant(&self, elem: &Self::Elem) -> Result<bool, TextExtractError>;

    /// Returns the top-level ancestor HWND (`GetAncestor(hwnd, GA_ROOT)`) for `hwnd`, or `0`
    /// when `hwnd == 0`.
    fn root_hwnd_for(&self, hwnd: usize) -> usize;

    /// Returns `true` when the top-level window `root_hwnd` has non-zero display affinity
    /// (or affinity cannot be queried). Called at most once per distinct `root_hwnd` per walk.
    fn is_root_hwnd_protected(&self, root_hwnd: usize) -> bool;

    /// Returns up to `max_raw` direct control-view children of `elem` plus the count of any
    /// additional raw children beyond `max_raw`, stopping early if `deadline` is reached.
    /// `children_already_cached` is `true` for roots whose direct children were prefetched
    /// alongside the root element.
    fn direct_children(
        &self,
        elem: &Self::Elem,
        children_already_cached: bool,
        max_raw: usize,
        deadline: Instant,
    ) -> Result<DirectChildren<Self::Elem>, TextExtractError>;
}

fn is_leaf_control_type(ct: ControlType) -> bool {
    matches!(
        ct,
        ControlType::Text
            | ControlType::Image
            | ControlType::Separator
            | ControlType::ScrollBar
            | ControlType::Thumb
            | ControlType::ProgressBar
    )
}

fn is_document_text_candidate(props: &RawElementProps) -> bool {
    props.control_type == ControlType::Document
        || (props.control_type == ControlType::Edit && props.is_multiline_edit)
}

struct BuiltNode {
    node: UiNode,
    native_hwnd: usize,
    is_protected: bool,
    wants_doc_text: bool,
    raw_limit_truncated: bool,
}

fn build_node_from_props<B: TreeBackend>(
    backend: &B,
    elem: &B::Elem,
    props: RawElementProps,
    is_popup: bool,
) -> BuiltNode {
    let native_hwnd = props.native_hwnd;
    let is_protected = props.is_protected_window;

    // Never read values, document text, or descendants from a display-affinity protected window.
    if is_protected {
        return BuiltNode {
            node: UiNode::new(props.control_type, ""),
            native_hwnd,
            is_protected: true,
            wants_doc_text: false,
            raw_limit_truncated: false,
        };
    }

    // Evaluate all three password signals BEFORE reading any value, range, or document text so
    // secret plaintext never enters a Rust `String`.
    let is_password = props.uia_is_password
        || props.edit_es_password
        || (props.legacy_state & MSAA_STATE_SYSTEM_PROTECTED) != 0;

    let is_doc_candidate = is_document_text_candidate(&props);
    let (value, range_value, value_raw_truncated) = if is_password || is_doc_candidate {
        // Password controls never expose values. Document and multiline Edit values are held
        // until after the subtree walk and descendant password check complete.
        (None, None, false)
    } else {
        let (decoded_val, rv) = backend.read_value_and_range(elem, None);
        match decoded_val {
            None => (None, rv, false),
            Some(DecodedField::RawLimitTruncated) => (None, rv, true),
            Some(DecodedField::Complete(s)) | Some(DecodedField::ReachedBound { text: s, .. }) => {
                (if s.is_empty() { None } else { Some(s) }, rv, false)
            }
        }
    };

    let wants_doc_text = !is_password && is_doc_candidate;
    let raw_limit_truncated = props.name_raw_truncated || value_raw_truncated;

    let scroll = if props.vertically_scrollable || props.horizontally_scrollable {
        Some(ScrollInfo {
            vertically_scrollable: props.vertically_scrollable,
            vertical_percent: props.vertical_percent,
            vertical_view_size: props.vertical_view_size,
            horizontally_scrollable: props.horizontally_scrollable,
            horizontal_view_size: props.horizontal_view_size,
        })
    } else {
        None
    };

    let mut node = UiNode {
        control_type: props.control_type,
        localized_type: props.localized_type,
        name: props.name,
        value,
        range_value,
        state: NodeState {
            enabled: props.enabled,
            focused: props.focused,
            offscreen: props.offscreen,
            password: is_password,
            read_only: props.read_only,
            toggle: props.toggle,
            selected: props.selected,
            expand_collapse: props.expand_collapse,
            is_dialog: is_popup || props.is_dialog,
            is_popup,
            is_document_text: is_doc_candidate,
        },
        rect: props.rect,
        local_rect: None,
        scroll,
        children: Vec::new(),
    };
    if is_password {
        node.scrub_password_value();
    }
    BuiltNode {
        node,
        native_hwnd,
        is_protected: false,
        wants_doc_text,
        raw_limit_truncated,
    }
}

struct WalkNode {
    node: UiNode,
    children: Vec<usize>,
    incomplete: bool,
    in_popup: bool,
    in_web: bool,
}

/// Iterative tree assembly so deep trees cannot overflow the stack.
fn assemble_tree(arena: &mut [Option<WalkNode>], root_idx: usize) -> Option<UiNode> {
    let mut stack: Vec<(usize, bool)> = vec![(root_idx, false)];
    let mut built: Vec<Option<UiNode>> = (0..arena.len()).map(|_| None).collect();

    while let Some((idx, expanded)) = stack.pop() {
        if expanded {
            let Some(mut entry) = arena.get_mut(idx).and_then(Option::take) else {
                continue;
            };
            entry.node.children.reserve(entry.children.len());
            for child_idx in entry.children {
                if let Some(child) = built.get_mut(child_idx).and_then(Option::take) {
                    entry.node.children.push(child);
                }
            }
            if let Some(slot) = built.get_mut(idx) {
                *slot = Some(entry.node);
            }
        } else {
            let Some(entry) = arena.get(idx).and_then(Option::as_ref) else {
                continue;
            };
            stack.push((idx, true));
            for &child_idx in entry.children.iter().rev() {
                stack.push((child_idx, false));
            }
        }
    }

    built.get_mut(root_idx).and_then(Option::take)
}

fn record_truncation(
    truncated: &mut bool,
    reason: &mut Option<TruncationReason>,
    new_reason: TruncationReason,
) {
    *truncated = true;
    if reason.is_none() {
        *reason = Some(new_reason);
    }
}

/// Result of one UIA tree walk together with a cheap Chromium-family readiness signal.
#[derive(Clone, Debug)]
pub(crate) struct UiaWalkOutcome {
    pub snapshot: TextSnapshot,
    pub browser_content_missing: bool,
    pub top_is_chromium: bool,
}

impl UiaWalkOutcome {
    #[cfg(test)]
    pub(crate) fn ready(snapshot: TextSnapshot) -> Self {
        Self {
            snapshot,
            browser_content_missing: false,
            top_is_chromium: false,
        }
    }
}

fn is_chromium_top_level_class(class_name: &str) -> bool {
    class_name.starts_with("Chrome_WidgetWin_")
}

fn is_chromium_render_widget_class(class_name: &str) -> bool {
    class_name == "Chrome_RenderWidgetHostHWND"
}

fn resolve_root_class_name(
    win32_class: Option<String>,
    uia_class: Option<String>,
) -> Option<String> {
    win32_class
        .filter(|s| !s.is_empty())
        .or_else(|| uia_class.filter(|s| !s.is_empty()))
}

fn arena_has_web_content(arena: &[Option<WalkNode>], top_is_chromium: bool) -> bool {
    arena.iter().flatten().any(|w| {
        !w.in_popup
            && w.node.control_type == ControlType::Document
            && (top_is_chromium || w.in_web)
            && (!w.children.is_empty()
                || w.node
                    .value
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty()))
    })
}

fn count_ocr_non_whitespace_chars(ocr_snap: &TextSnapshot) -> usize {
    ocr_snap
        .roots
        .iter()
        .map(|node| node.name.chars().filter(|c| !c.is_whitespace()).count())
        .sum()
}

fn count_uia_non_whitespace_chars(snap: &TextSnapshot) -> usize {
    let mut total = 0usize;
    let mut stack: Vec<(&UiNode, bool)> = snap.roots.iter().map(|r| (r, true)).collect();
    while let Some((node, is_root)) = stack.pop() {
        if node.control_type == ControlType::TitleBar {
            continue;
        }
        let is_window_title = is_root && node.control_type == ControlType::Window;
        if !is_window_title {
            total += node.name.chars().filter(|c| !c.is_whitespace()).count();
        }
        if !node.state.password
            && let Some(val) = node.value.as_deref()
        {
            total += val.chars().filter(|c| !c.is_whitespace()).count();
        }
        for child in &node.children {
            stack.push((child, false));
        }
    }
    total
}

/// Container-batched BFS walk enforcing depth, per-container child, visited-node,
/// document-text, password-isolation, and wall-clock limits.
#[cfg(test)]
pub(crate) fn walk_tree<B: TreeBackend>(
    backend: &B,
    target_hwnd: usize,
    window_title: &str,
    geometry: CaptureGeometry,
    caps: FormatCaps,
    deadline: Instant,
) -> Result<TextSnapshot, TextExtractError> {
    walk_tree_detailed(backend, target_hwnd, window_title, geometry, caps, deadline)
        .map(|outcome| outcome.snapshot)
}

/// Same as [`walk_tree`], additionally reporting whether a Chromium-family window produced
/// no web page content (`Document` with at least one child or non-empty text).
pub(crate) fn walk_tree_detailed<B: TreeBackend>(
    backend: &B,
    target_hwnd: usize,
    window_title: &str,
    geometry: CaptureGeometry,
    caps: FormatCaps,
    deadline: Instant,
) -> Result<UiaWalkOutcome, TextExtractError> {
    let open = backend.open_roots(target_hwnd)?;
    let allowed_popups = open.allowed_popups;
    let mut arena: Vec<Option<WalkNode>> = Vec::new();
    let mut root_indices: Vec<usize> = Vec::new();
    let mut seen_hwnds: HashSet<usize> = HashSet::new();
    let mut root_hwnd_cache: HashMap<usize, usize> = HashMap::new();
    let mut protected_hwnd_cache: HashMap<usize, bool> = HashMap::new();
    let mut doc_candidates: Vec<(usize, B::Elem)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut truncated = false;
    let mut truncation_reason: Option<TruncationReason> = None;
    let mut top_is_chromium = false;
    let mut has_embedded_web = false;
    let doc_window = caps
        .max_document_text_chars
        .min(DEFAULT_MAX_DOCUMENT_TEXT_CHARS)
        .saturating_add(RAW_DOC_SCAN_MARGIN_CHARS)
        .saturating_add(1);
    let mut doc_raw_remaining = doc_window;
    let max_visited = caps.max_visited_nodes.clamp(1, DEFAULT_MAX_VISITED_NODES);
    let max_children = caps
        .max_children_per_container
        .clamp(1, DEFAULT_MAX_CHILDREN_PER_CONTAINER);
    let max_raw_children = MAX_RAW_CHILDREN_SCAN.max(max_children);
    let mut noted_subtree_unreadable = false;

    if open.skipped_popups > 0 {
        record_truncation(
            &mut truncated,
            &mut truncation_reason,
            TruncationReason::PopupCap,
        );
        let noun = if open.skipped_popups == 1 {
            "popup"
        } else {
            "popups"
        };
        notes.push(format!(
            "{} additional owned {noun} skipped (limit {MAX_OWNED_POPUPS})",
            open.skipped_popups
        ));
    }
    if open.unreadable_popups > 0 {
        record_truncation(
            &mut truncated,
            &mut truncation_reason,
            TruncationReason::SubtreeUnreadable,
        );
        let noun = if open.unreadable_popups == 1 {
            "popup"
        } else {
            "popups"
        };
        if notes.len() < 8 {
            notes.push(format!(
                "{} owned {noun} could not be read",
                open.unreadable_popups
            ));
        }
    }

    // Walk each root in turn (primary window first, then any owned popups) so owned popups
    // already nested inside the primary UIA tree are not duplicated as extra roots.
    for (root_elem, is_popup) in open.roots {
        if Instant::now() >= deadline {
            record_truncation(
                &mut truncated,
                &mut truncation_reason,
                TruncationReason::Timeout,
            );
            break;
        }
        if arena.len() >= max_visited {
            record_truncation(
                &mut truncated,
                &mut truncation_reason,
                TruncationReason::VisitedCap,
            );
            break;
        }
        let mut root_props = backend.read_base_props(&root_elem, None);
        if !root_props.is_protected_window && root_props.native_hwnd != 0 {
            let rh = *root_hwnd_cache
                .entry(root_props.native_hwnd)
                .or_insert_with(|| backend.root_hwnd_for(root_props.native_hwnd));
            if rh != 0
                && *protected_hwnd_cache
                    .entry(rh)
                    .or_insert_with(|| backend.is_root_hwnd_protected(rh))
            {
                root_props.is_protected_window = true;
            }
        }
        let root_is_render_widget = !is_popup
            && root_props
                .class_name
                .as_deref()
                .is_some_and(is_chromium_render_widget_class);
        if !is_popup
            && root_props
                .class_name
                .as_deref()
                .is_some_and(is_chromium_top_level_class)
        {
            top_is_chromium = true;
        }
        if root_is_render_widget {
            has_embedded_web = true;
        }
        let built = build_node_from_props(backend, &root_elem, root_props, is_popup);
        if built.is_protected {
            if !is_popup {
                return Err(TextExtractError::ProtectedWindow(
                    "Target window is protected against screen capture (display affinity is set)."
                        .into(),
                ));
            }
            continue;
        }
        if built.raw_limit_truncated {
            record_truncation(
                &mut truncated,
                &mut truncation_reason,
                TruncationReason::ByteCap,
            );
        }
        if is_popup && built.native_hwnd != 0 && seen_hwnds.contains(&built.native_hwnd) {
            continue;
        }
        let current_root_hwnd = built.native_hwnd;
        if current_root_hwnd != 0 {
            seen_hwnds.insert(current_root_hwnd);
        }

        let root_idx = arena.len();
        let is_pw = built.node.state.password;
        if built.wants_doc_text {
            doc_candidates.push((root_idx, root_elem.clone()));
        }
        arena.push(Some(WalkNode {
            node: built.node,
            children: Vec::new(),
            incomplete: false,
            in_popup: is_popup,
            in_web: root_is_render_widget,
        }));
        root_indices.push(root_idx);

        let mut queue: VecDeque<(B::Elem, usize, usize, bool)> = VecDeque::new();
        if !is_pw {
            queue.push_back((root_elem, root_idx, 0, true));
        }

        let mark_incomplete = |arena: &mut [Option<WalkNode>], idx: usize| {
            if let Some(w) = arena.get_mut(idx).and_then(Option::as_mut) {
                w.incomplete = true;
            }
        };

        while let Some((elem, node_idx, depth, children_already_cached)) = queue.pop_front() {
            if Instant::now() >= deadline {
                mark_incomplete(&mut arena, node_idx);
                for &(_, q_idx, _, _) in &queue {
                    mark_incomplete(&mut arena, q_idx);
                }
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::Timeout,
                );
                break;
            }

            // Stop BEFORE direct_children when the visited-node budget is already exhausted so
            // no further cross-process calls or spurious ChildrenCap notes occur.
            if arena.len() >= max_visited {
                mark_incomplete(&mut arena, node_idx);
                for &(_, q_idx, _, _) in &queue {
                    mark_incomplete(&mut arena, q_idx);
                }
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::VisitedCap,
                );
                break;
            }

            let direct = match backend.direct_children(
                &elem,
                children_already_cached,
                max_raw_children,
                deadline,
            ) {
                Ok(d) => d,
                Err(err) => {
                    mark_incomplete(&mut arena, node_idx);
                    let reason = if matches!(err, TextExtractError::Timeout(_)) {
                        TruncationReason::Timeout
                    } else {
                        TruncationReason::SubtreeUnreadable
                    };
                    record_truncation(&mut truncated, &mut truncation_reason, reason);
                    if !noted_subtree_unreadable && notes.len() < 8 {
                        notes.push("some child elements could not be read".into());
                        noted_subtree_unreadable = true;
                    }
                    continue;
                }
            };
            if direct.failed_reads > 0 {
                mark_incomplete(&mut arena, node_idx);
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::SubtreeUnreadable,
                );
                if !noted_subtree_unreadable && notes.len() < 8 {
                    notes.push("some child elements could not be read".into());
                    noted_subtree_unreadable = true;
                }
            }
            if Instant::now() >= deadline {
                mark_incomplete(&mut arena, node_idx);
                for &(_, q_idx, _, _) in &queue {
                    mark_incomplete(&mut arena, q_idx);
                }
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::Timeout,
                );
                break;
            }
            if direct.elems.is_empty() && direct.omitted_raw == 0 {
                continue;
            }

            if depth >= caps.max_depth {
                mark_incomplete(&mut arena, node_idx);
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::DepthCap,
                );
                continue;
            }

            // Scan at most `max_raw_children` (4,000) raw children reading ONLY cheap cached
            // fields (bounding rect, offscreen state, control type, and native HWND scope);
            // defer full base properties (name, localized type, states) and value/range/document
            // reads until after up to `max_children` (500) children are chosen.
            let mut raw_children: Vec<(B::Elem, ChildScanProps, bool, bool)> =
                Vec::with_capacity(direct.elems.len().min(max_children));
            let mut extra_omitted = direct.omitted_raw;
            let mut hit_timeout_in_children = false;
            let parent_in_popup = arena[node_idx].as_ref().is_some_and(|w| w.in_popup);
            for (ci, child_elem) in direct.elems.into_iter().enumerate() {
                if ci >= max_raw_children {
                    extra_omitted = extra_omitted.saturating_add(1);
                    continue;
                }
                if Instant::now() >= deadline {
                    mark_incomplete(&mut arena, node_idx);
                    for &(_, q_idx, _, _) in &queue {
                        mark_incomplete(&mut arena, q_idx);
                    }
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::Timeout,
                    );
                    hit_timeout_in_children = true;
                    break;
                }
                let mut scan = backend.read_scan_props(&child_elem);
                // Resolve GA_ROOT and display affinity at most once per distinct HWND per walk.
                let (in_scope, is_nested_popup) = if scan.native_hwnd != 0 {
                    let root_hwnd = *root_hwnd_cache
                        .entry(scan.native_hwnd)
                        .or_insert_with(|| backend.root_hwnd_for(scan.native_hwnd));
                    if !scan.is_protected_window
                        && root_hwnd != 0
                        && *protected_hwnd_cache
                            .entry(root_hwnd)
                            .or_insert_with(|| backend.is_root_hwnd_protected(root_hwnd))
                    {
                        scan.is_protected_window = true;
                    }
                    if scan.is_protected_window {
                        mark_incomplete(&mut arena, node_idx);
                        continue;
                    }
                    if root_hwnd != target_hwnd && !allowed_popups.contains(&root_hwnd) {
                        (false, false)
                    } else {
                        // Any nested top-level HWND in the allowed popup list is a popup node
                        // regardless of control type (Window, Pane, Menu, List, Unknown, etc.).
                        let is_allowed_popup_root = root_hwnd == scan.native_hwnd
                            && scan.native_hwnd != target_hwnd
                            && scan.native_hwnd != current_root_hwnd
                            && allowed_popups.contains(&scan.native_hwnd);
                        let enters_popup_from_target = !parent_in_popup
                            && root_hwnd != target_hwnd
                            && allowed_popups.contains(&root_hwnd);
                        (true, is_allowed_popup_root || enters_popup_from_target)
                    }
                } else {
                    if scan.is_protected_window {
                        mark_incomplete(&mut arena, node_idx);
                        continue;
                    }
                    (true, false)
                };
                if !in_scope {
                    continue;
                }

                let is_vis = !scan.offscreen
                    && scan
                        .rect
                        .is_some_and(|r| geometry.map_screen_rect(r).is_some());
                raw_children.push((child_elem, scan, is_nested_popup, is_vis));
            }

            let picked_children: Vec<(B::Elem, ChildScanProps, bool)> =
                if raw_children.len() > max_children || extra_omitted > 0 {
                    mark_incomplete(&mut arena, node_idx);
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::ChildrenCap,
                    );
                    let mut onscreen = Vec::new();
                    let mut offscreen = Vec::new();
                    for (ce, sc, fd, vis) in raw_children {
                        if vis {
                            onscreen.push((ce, sc, fd));
                        } else {
                            offscreen.push((ce, sc, fd));
                        }
                    }
                    let total = onscreen.len() + offscreen.len();
                    let mut picked = Vec::with_capacity(max_children);
                    for item in onscreen.into_iter().chain(offscreen) {
                        if picked.len() >= max_children {
                            break;
                        }
                        picked.push(item);
                    }
                    let dropped = total
                        .saturating_sub(picked.len())
                        .saturating_add(extra_omitted);
                    if dropped > 0 && notes.len() < 8 {
                        let parent_name = arena[node_idx]
                            .as_ref()
                            .map(|w| w.node.name.as_str())
                            .unwrap_or("");
                        notes.push(raw_container_more_items_note(dropped, parent_name));
                    }
                    picked
                } else {
                    raw_children
                        .into_iter()
                        .map(|(ce, sc, fd, _)| (ce, sc, fd))
                        .collect()
                };

            let mut child_indices = Vec::with_capacity(picked_children.len());
            let mut hit_visited_cap = false;

            for (child_elem, child_scan, force_dialog) in picked_children {
                if Instant::now() >= deadline {
                    mark_incomplete(&mut arena, node_idx);
                    for &(_, q_idx, _, _) in &queue {
                        mark_incomplete(&mut arena, q_idx);
                    }
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::Timeout,
                    );
                    hit_timeout_in_children = true;
                    break;
                }
                if arena.len() >= max_visited {
                    mark_incomplete(&mut arena, node_idx);
                    for &(_, q_idx, _, _) in &queue {
                        mark_incomplete(&mut arena, q_idx);
                    }
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::VisitedCap,
                    );
                    hit_visited_cap = true;
                    break;
                }
                let child_props = backend.read_base_props(&child_elem, Some(&child_scan));
                let child_is_render_widget = !parent_in_popup
                    && !force_dialog
                    && child_props
                        .class_name
                        .as_deref()
                        .is_some_and(is_chromium_render_widget_class);
                if child_is_render_widget {
                    has_embedded_web = true;
                }
                let built_child =
                    build_node_from_props(backend, &child_elem, child_props, force_dialog);
                if built_child.is_protected {
                    mark_incomplete(&mut arena, node_idx);
                    continue;
                }
                if built_child.raw_limit_truncated {
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::ByteCap,
                    );
                }
                if built_child.native_hwnd != 0 {
                    seen_hwnds.insert(built_child.native_hwnd);
                }
                // Never descend into children of a password control or leaf control types.
                let expand = !built_child.node.state.password
                    && !is_leaf_control_type(built_child.node.control_type);
                let child_idx = arena.len();
                if built_child.wants_doc_text {
                    doc_candidates.push((child_idx, child_elem.clone()));
                }
                let (parent_in_popup_flag, parent_in_web) = arena[node_idx]
                    .as_ref()
                    .map(|w| (w.in_popup, w.in_web))
                    .unwrap_or((false, false));
                let child_in_popup = parent_in_popup_flag || force_dialog;
                let child_in_web = !child_in_popup && (parent_in_web || child_is_render_widget);
                arena.push(Some(WalkNode {
                    node: built_child.node,
                    children: Vec::new(),
                    incomplete: false,
                    in_popup: child_in_popup,
                    in_web: child_in_web,
                }));
                child_indices.push(child_idx);
                if expand {
                    queue.push_back((child_elem, child_idx, depth + 1, false));
                }
            }

            if let Some(parent) = arena[node_idx].as_mut() {
                parent.children = child_indices;
            }
            if hit_visited_cap || hit_timeout_in_children {
                break;
            }
        }
    }

    if root_indices.is_empty() {
        return Err(TextExtractError::Timeout(
            "UI Automation timed out before reading the target window.".into(),
        ));
    }

    // Read document text only AFTER the subtree walk so a Document or multiline Edit whose
    // subtree contains any password control or was not completely walked never exposes
    // document-range text.
    if !doc_candidates.is_empty() {
        let mut subtree_has_password = vec![false; arena.len()];
        let mut subtree_incomplete = vec![false; arena.len()];
        // BFS inserts children strictly after parents, so reverse arena order is bottom-up.
        for idx in (0..arena.len()).rev() {
            if let Some(entry) = arena[idx].as_ref() {
                let has_pw = entry.node.state.password
                    || entry.children.iter().any(|&c| subtree_has_password[c]);
                let inc = entry.incomplete || entry.children.iter().any(|&c| subtree_incomplete[c]);
                subtree_has_password[idx] = has_pw;
                subtree_incomplete[idx] = inc;
            }
        }

        let mut noted_pw_omit = false;
        let mut noted_inc_omit = false;
        let mut noted_pw_check_fail = false;
        for (idx, elem) in doc_candidates {
            if subtree_has_password[idx] {
                if !noted_pw_omit {
                    notes.push("document text omitted: subtree contains a password control".into());
                    noted_pw_omit = true;
                }
                continue;
            }
            if subtree_incomplete[idx] {
                if !noted_inc_omit {
                    notes.push("document text omitted: subtree was not completely walked".into());
                    noted_inc_omit = true;
                }
                continue;
            }
            if Instant::now() >= deadline {
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::Timeout,
                );
                notes.push("document text omitted: time limit reached".into());
                break;
            }
            // Always run the read-only descendant password check before emitting document text
            // because the control-view walk can skip leaf types, scope-filtered subtrees, or
            // non-control elements. Found, error, or timeout fails closed.
            match backend.has_password_descendant(&elem) {
                Ok(false) => {}
                Ok(true) => {
                    if !noted_pw_omit {
                        notes.push(
                            "document text omitted: subtree contains a password control".into(),
                        );
                        noted_pw_omit = true;
                    }
                    continue;
                }
                Err(err) => {
                    if matches!(err, TextExtractError::Timeout(_)) {
                        record_truncation(
                            &mut truncated,
                            &mut truncation_reason,
                            TruncationReason::Timeout,
                        );
                    }
                    if !noted_pw_check_fail {
                        notes
                            .push("document text omitted: password descendant check failed".into());
                        noted_pw_check_fail = true;
                    }
                    continue;
                }
            }
            if Instant::now() >= deadline {
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::Timeout,
                );
                notes.push("document text omitted: time limit reached".into());
                break;
            }
            if doc_raw_remaining == 0 {
                record_truncation(
                    &mut truncated,
                    &mut truncation_reason,
                    TruncationReason::DocumentTextCap,
                );
                continue;
            }
            let (val_doc, rv) = backend.read_value_and_range(&elem, Some(doc_window));
            if let Some(entry) = arena[idx].as_mut()
                && entry.node.range_value.is_none()
            {
                entry.node.range_value = rv;
            }
            let doc_field = match val_doc {
                Some(DecodedField::RawLimitTruncated) => Some(DecodedField::RawLimitTruncated),
                Some(DecodedField::Complete(s)) if s.is_empty() => {
                    backend.read_document_text(&elem, doc_window)
                }
                Some(other) => Some(other),
                None => backend.read_document_text(&elem, doc_window),
            };
            match doc_field {
                Some(DecodedField::RawLimitTruncated) => {
                    record_truncation(
                        &mut truncated,
                        &mut truncation_reason,
                        TruncationReason::DocumentTextCap,
                    );
                }
                Some(DecodedField::ReachedBound { text, had_more }) => {
                    if had_more {
                        record_truncation(
                            &mut truncated,
                            &mut truncation_reason,
                            TruncationReason::DocumentTextCap,
                        );
                    }
                    doc_raw_remaining = 0;
                    if !text.is_empty()
                        && let Some(entry) = arena[idx].as_mut()
                    {
                        entry.node.value = Some(text);
                        entry.node.state.is_document_text = true;
                    }
                }
                Some(DecodedField::Complete(text)) if !text.is_empty() => {
                    let count = text.chars().count();
                    doc_raw_remaining = doc_raw_remaining.saturating_sub(count);
                    if let Some(entry) = arena[idx].as_mut() {
                        entry.node.value = Some(text);
                        entry.node.state.is_document_text = true;
                    }
                }
                Some(DecodedField::Complete(_)) | None => {}
            }
        }
    }

    let is_chromium_window = top_is_chromium || has_embedded_web;
    let has_web_content = arena_has_web_content(&arena, top_is_chromium);
    let browser_content_missing = is_chromium_window && !has_web_content;

    let mut roots = Vec::with_capacity(root_indices.len());
    for idx in root_indices {
        if let Some(root) = assemble_tree(&mut arena, idx) {
            roots.push(root);
        }
    }

    let snapshot = TextSnapshot {
        source: TextSource::Uia,
        window_title: window_title.to_string(),
        geometry,
        roots,
        notes,
        upstream_truncated: truncated,
        upstream_truncation_reason: truncation_reason,
    };
    Ok(UiaWalkOutcome {
        snapshot,
        browser_content_missing,
        top_is_chromium,
    })
}

/// Strict read-only UIA property allowlist cached on every container-batched fetch.
const CACHED_PROPERTIES: &[UIA_PROPERTY_ID] = &[
    UIA_ControlTypePropertyId,
    UIA_ClassNamePropertyId,
    UIA_LocalizedControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_NativeWindowHandlePropertyId,
    UIA_IsDialogPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsEnabledPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_RangeValueValuePropertyId,
    UIA_RangeValueMinimumPropertyId,
    UIA_RangeValueMaximumPropertyId,
    UIA_ScrollVerticallyScrollablePropertyId,
    UIA_ScrollVerticalViewSizePropertyId,
    UIA_ScrollVerticalScrollPercentPropertyId,
    UIA_ScrollHorizontallyScrollablePropertyId,
    UIA_ScrollHorizontalViewSizePropertyId,
    UIA_LegacyIAccessibleValuePropertyId,
    UIA_LegacyIAccessibleStatePropertyId,
];

fn build_cache_request(
    automation: &IUIAutomation2,
    scope: TreeScope,
) -> windows::core::Result<IUIAutomationCacheRequest> {
    // SAFETY: `automation` is a valid `IUIAutomation2` interface on the MTA worker thread.
    unsafe {
        let req = automation.CreateCacheRequest()?;
        let cond = automation.ControlViewCondition()?;
        req.SetTreeFilter(&cond)?;
        req.SetTreeScope(scope)?;
        req.SetAutomationElementMode(AutomationElementMode_Full)?;
        for &prop_id in CACHED_PROPERTIES {
            req.AddProperty(prop_id)?;
        }
        Ok(req)
    }
}

#[allow(non_upper_case_globals)]
fn map_control_type(id: windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID) -> ControlType {
    match id {
        UIA_WindowControlTypeId => ControlType::Window,
        UIA_ButtonControlTypeId => ControlType::Button,
        UIA_SplitButtonControlTypeId => ControlType::SplitButton,
        UIA_CheckBoxControlTypeId => ControlType::CheckBox,
        UIA_RadioButtonControlTypeId => ControlType::RadioButton,
        UIA_EditControlTypeId => ControlType::Edit,
        UIA_ComboBoxControlTypeId => ControlType::ComboBox,
        UIA_SliderControlTypeId => ControlType::Slider,
        UIA_SpinnerControlTypeId => ControlType::Spinner,
        UIA_HyperlinkControlTypeId => ControlType::Hyperlink,
        UIA_TabItemControlTypeId => ControlType::TabItem,
        UIA_MenuItemControlTypeId => ControlType::MenuItem,
        UIA_TreeItemControlTypeId => ControlType::TreeItem,
        UIA_ListItemControlTypeId => ControlType::ListItem,
        UIA_DataItemControlTypeId => ControlType::DataItem,
        UIA_HeaderControlTypeId => ControlType::Header,
        UIA_HeaderItemControlTypeId => ControlType::HeaderItem,
        UIA_TextControlTypeId => ControlType::Text,
        UIA_DocumentControlTypeId => ControlType::Document,
        UIA_ProgressBarControlTypeId => ControlType::ProgressBar,
        UIA_ImageControlTypeId => ControlType::Image,
        UIA_GroupControlTypeId => ControlType::Group,
        UIA_PaneControlTypeId => ControlType::Pane,
        UIA_ToolBarControlTypeId => ControlType::ToolBar,
        UIA_StatusBarControlTypeId => ControlType::StatusBar,
        UIA_TabControlTypeId => ControlType::Tab,
        UIA_ListControlTypeId => ControlType::List,
        UIA_TreeControlTypeId => ControlType::Tree,
        UIA_MenuControlTypeId => ControlType::Menu,
        UIA_MenuBarControlTypeId => ControlType::MenuBar,
        UIA_TitleBarControlTypeId => ControlType::TitleBar,
        UIA_TableControlTypeId => ControlType::Table,
        UIA_DataGridControlTypeId => ControlType::DataGrid,
        UIA_ScrollBarControlTypeId => ControlType::ScrollBar,
        UIA_ThumbControlTypeId => ControlType::Thumb,
        UIA_SeparatorControlTypeId => ControlType::Separator,
        UIA_CustomControlTypeId => ControlType::Custom,
        _ => ControlType::Unknown,
    }
}

fn variant_bool(var: &VARIANT) -> Option<bool> {
    if var.vt() != VT_BOOL {
        return None;
    }
    // SAFETY: `vt() == VT_BOOL` guarantees `boolVal` is the active union member.
    Some(unsafe { var.Anonymous.Anonymous.Anonymous.boolVal.as_bool() })
}

fn variant_i32(var: &VARIANT) -> Option<i32> {
    match var.vt() {
        // SAFETY: Each arm checks the exact `VARENUM` tag before reading that union member.
        VT_I4 => Some(unsafe { var.Anonymous.Anonymous.Anonymous.lVal }),
        VT_INT => Some(unsafe { var.Anonymous.Anonymous.Anonymous.intVal }),
        VT_UI4 => Some(unsafe { var.Anonymous.Anonymous.Anonymous.ulVal as i32 }),
        VT_UINT => Some(unsafe { var.Anonymous.Anonymous.Anonymous.uintVal as i32 }),
        VT_I2 => Some(i32::from(unsafe { var.Anonymous.Anonymous.Anonymous.iVal })),
        _ => None,
    }
}

fn variant_u32(var: &VARIANT) -> Option<u32> {
    match var.vt() {
        // SAFETY: Each arm checks the exact `VARENUM` tag before reading that union member.
        VT_UI4 => Some(unsafe { var.Anonymous.Anonymous.Anonymous.ulVal }),
        VT_UINT => Some(unsafe { var.Anonymous.Anonymous.Anonymous.uintVal }),
        VT_I4 => Some(unsafe { var.Anonymous.Anonymous.Anonymous.lVal as u32 }),
        VT_INT => Some(unsafe { var.Anonymous.Anonymous.Anonymous.intVal as u32 }),
        _ => None,
    }
}

fn variant_f64(var: &VARIANT) -> Option<f64> {
    match var.vt() {
        // SAFETY: Each arm checks the exact `VARENUM` tag before reading that union member.
        VT_R8 => Some(unsafe { var.Anonymous.Anonymous.Anonymous.dblVal }),
        VT_R4 => Some(f64::from(unsafe {
            var.Anonymous.Anonymous.Anonymous.fltVal
        })),
        VT_I4 => Some(f64::from(unsafe { var.Anonymous.Anonymous.Anonymous.lVal })),
        _ => None,
    }
}

fn decode_bstr_bounded(units: &[u16], max_code_units: usize) -> String {
    let mut len = units.len().min(max_code_units);
    // Avoid splitting a UTF-16 surrogate pair at the truncation boundary.
    if len > 0 && len < units.len() && (0xD800..=0xDBFF).contains(&units[len - 1]) {
        len -= 1;
    }
    String::from_utf16_lossy(&units[..len])
}

/// Decodes `units` as UTF-16 while dropping Unicode format (`Cf`) characters matched by
/// `screenz_core::agent_text::is_unicode_format_char`, stopping once `max_kept_chars` kept
/// characters have been collected or `max_raw_units` raw UTF-16 code units have been scanned.
///
/// Line breaks, tabs, and all other non-format characters are preserved unchanged.
/// If decoding hits `max_raw_units` (or `source_may_have_more` at/near `max_raw_units`) before
/// reaching `max_kept_chars`, returns [`DecodedField::RawLimitTruncated`] so callers emit no
/// partial text that downstream scanning could mistake for a complete piece.
pub(crate) fn decode_utf16_kept_bounded(
    units: &[u16],
    max_kept_chars: usize,
    max_raw_units: usize,
    source_may_have_more: bool,
) -> DecodedField {
    let hit_slice_cap = units.len() > max_raw_units;
    let raw_may_be_truncated = hit_slice_cap
        || (source_may_have_more
            && !units.is_empty()
            && units.len() >= max_raw_units.saturating_sub(1));
    let mut scan_len = units.len().min(max_raw_units);
    // Avoid turning a split surrogate pair at the raw boundary into U+FFFD.
    if scan_len > 0
        && (scan_len < units.len() || raw_may_be_truncated)
        && (0xD800..=0xDBFF).contains(&units[scan_len - 1])
    {
        scan_len -= 1;
    }

    let slice = &units[..scan_len];
    let mut out = String::with_capacity(max_kept_chars.min(slice.len()));
    let mut kept = 0usize;
    let mut i = 0usize;
    let len = slice.len();
    while i < len {
        let u = slice[i];
        i += 1;
        // Fast paths: all code points below U+00AD are non-format BMP scalar values, and U+200B
        // (ZERO WIDTH SPACE) is the most common format character.
        if u < 0x00AD {
            if kept == max_kept_chars {
                return DecodedField::ReachedBound {
                    text: out,
                    had_more: true,
                };
            }
            out.push(u as u8 as char);
            kept += 1;
            continue;
        }
        if u == 0x200B {
            continue;
        }
        let ch = if !(0xD800..=0xDFFF).contains(&u) {
            char::from_u32(u32::from(u)).unwrap_or(char::REPLACEMENT_CHARACTER)
        } else if u <= 0xDBFF && i < len {
            let low = slice[i];
            if (0xDC00..=0xDFFF).contains(&low) {
                i += 1;
                let cp = 0x10000 + (((u32::from(u) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER)
            } else {
                char::REPLACEMENT_CHARACTER
            }
        } else {
            char::REPLACEMENT_CHARACTER
        };
        if is_unicode_format_char(ch) {
            continue;
        }
        if kept == max_kept_chars {
            return DecodedField::ReachedBound {
                text: out,
                had_more: true,
            };
        }
        out.push(ch);
        kept += 1;
    }

    if kept == max_kept_chars {
        return DecodedField::ReachedBound {
            text: out,
            had_more: raw_may_be_truncated,
        };
    }
    if raw_may_be_truncated {
        return DecodedField::RawLimitTruncated;
    }
    DecodedField::Complete(out)
}

fn variant_string_kept_bounded(var: &VARIANT, max_kept_chars: usize) -> Option<DecodedField> {
    if var.vt() != VT_BSTR {
        return None;
    }
    // SAFETY: `vt() == VT_BSTR` guarantees `bstrVal` is the active union member.
    Some(unsafe {
        decode_utf16_kept_bounded(
            &var.Anonymous.Anonymous.Anonymous.bstrVal,
            max_kept_chars,
            MAX_RAW_BSTR_UNITS,
            false,
        )
    })
}

fn cached_prop(elem: &IUIAutomationElement, prop_id: UIA_PROPERTY_ID) -> Option<VARIANT> {
    // Pass `ignoredefaultvalue = true` so unsupported pattern properties return
    // `ReservedNotSupportedValue` (`VT_UNKNOWN`) instead of synthetic zero/false defaults.
    // SAFETY: `elem` is a cached `IUIAutomationElement` on the MTA worker thread.
    unsafe { elem.GetCachedPropertyValueEx(prop_id, true) }.ok()
}

fn hwnd_class_name(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut buf = [0u16; MAX_DECODE_CLASS_NAME_UNITS];
    // SAFETY: `GetClassNameW` writes at most `buf.len()` UTF-16 units into `buf`.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

fn class_name_is_edit(name: &str) -> bool {
    name.eq_ignore_ascii_case("Edit") || name.to_ascii_lowercase().contains("richedit")
}

fn hwnd_is_edit_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: `GetClassNameW` writes at most `buf.len()` UTF-16 units into `buf`.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        let name = String::from_utf16_lossy(&buf[..len as usize]);
        if class_name_is_edit(&name) {
            return true;
        }
    }
    let mut real_buf = [0u16; 64];
    // SAFETY: `RealGetWindowClassW` writes at most `real_buf.len()` UTF-16 units into `real_buf`.
    let real_len = unsafe { RealGetWindowClassW(hwnd, &mut real_buf) };
    if real_len > 0 {
        let real_name = String::from_utf16_lossy(&real_buf[..real_len as usize]);
        return class_name_is_edit(&real_name);
    }
    false
}

fn hwnd_has_es_password(hwnd: HWND, ct: ControlType) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // Lower 16 style bits are class-specific (0x0020 is ES_PASSWORD on Edit but BS_LEFTTEXT
    // on Button and CBS_OWNERDRAWVARIABLE on ComboBox), so check ES_PASSWORD only on edits.
    if ct != ControlType::Edit && !hwnd_is_edit_class(hwnd) {
        return false;
    }
    // SAFETY: `GetWindowLongW(hwnd, GWL_STYLE)` is read-only.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    (style & WIN32_ES_PASSWORD) != 0
}

fn hwnd_is_multiline_edit(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: `GetWindowLongW(hwnd, GWL_STYLE)` is read-only.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    (style & WIN32_ES_MULTILINE) != 0
}

struct ComUiaSession {
    automation: IUIAutomation2,
    root_cache_req: IUIAutomationCacheRequest,
    child_cache_req: IUIAutomationCacheRequest,
    password_cond: IUIAutomationCondition,
}

impl ComUiaSession {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: Called on the dedicated MTA worker thread after `RoMta::enter()`.
        let automation: IUIAutomation2 =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
        // SAFETY: Configuring safety and timeout properties on our own `IUIAutomation2` instance.
        unsafe {
            automation.SetAutoSetFocus(false)?;
            automation.SetConnectionTimeout(UIA_CONNECTION_TIMEOUT_MS)?;
            automation.SetTransactionTimeout(UIA_TRANSACTION_TIMEOUT_MS)?;
        }
        let scope = TreeScope(TreeScope_Element.0 | TreeScope_Children.0);
        let root_cache_req = build_cache_request(&automation, scope)?;
        let child_cache_req = build_cache_request(&automation, TreeScope_Children)?;
        let pw_var = VARIANT::from(true);
        // SAFETY: `CreatePropertyCondition` constructs a read-only `IsPassword == true` query.
        let password_cond =
            unsafe { automation.CreatePropertyCondition(UIA_IsPasswordPropertyId, &pw_var)? };
        Ok(Self {
            automation,
            root_cache_req,
            child_cache_req,
            password_cond,
        })
    }
}

impl TreeBackend for ComUiaSession {
    type Elem = IUIAutomationElement;

    fn open_roots(&self, target_hwnd: usize) -> Result<OpenRoots<Self::Elem>, TextExtractError> {
        let primary = HWND(target_hwnd as *mut core::ffi::c_void);
        let popups = collect_owned_popups(primary);
        let allowed_popups: HashSet<usize> = popups.handles.iter().map(|h| h.0 as usize).collect();
        let mut handles: Vec<(HWND, bool)> = vec![(primary, false)];
        for popup in popups.handles {
            handles.push((popup, true));
        }

        let mut roots = Vec::with_capacity(handles.len());
        let mut unreadable_popups = 0usize;
        for (target, is_popup) in handles {
            // SAFETY: `ElementFromHandleBuildCache` fetches the target HWND root and its direct
            // control-view children with the allowlisted read-only properties only.
            match unsafe {
                self.automation
                    .ElementFromHandleBuildCache(target, &self.root_cache_req)
            } {
                Ok(elem) => roots.push((elem, is_popup)),
                Err(e) => {
                    if !is_popup {
                        return Err(classify_open_root_hresult(e.code().0));
                    }
                    unreadable_popups = unreadable_popups.saturating_add(1);
                }
            }
        }
        Ok(OpenRoots {
            roots,
            allowed_popups,
            skipped_popups: popups.skipped,
            unreadable_popups,
        })
    }

    fn read_scan_props(&self, elem: &Self::Elem) -> ChildScanProps {
        // SAFETY: Reads strictly the cheap local cached properties (control type, bounding
        // rectangle, offscreen state, and native HWND) without decoding strings, calling
        // Win32 window queries, or reading pattern values.
        let raw_ct = unsafe { elem.CachedControlType() }.unwrap_or(UIA_CustomControlTypeId);
        let control_type = map_control_type(raw_ct);
        let rect = unsafe { elem.CachedBoundingRectangle() }
            .ok()
            .and_then(|r: RECT| {
                let sr = ScreenRect::new(r.left, r.top, r.right, r.bottom);
                if sr.is_empty() { None } else { Some(sr) }
            });
        let offscreen = unsafe { elem.CachedIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let native_hwnd = unsafe { elem.CachedNativeWindowHandle() }.unwrap_or_default();
        ChildScanProps {
            control_type,
            rect,
            offscreen,
            native_hwnd: native_hwnd.0 as usize,
            is_protected_window: false,
        }
    }

    fn read_base_props(&self, elem: &Self::Elem, scan: Option<&ChildScanProps>) -> RawElementProps {
        // SAFETY: All `Cached*` accessors read strictly from the local cache populated by
        // `ElementFromHandleBuildCache` / `BuildUpdatedCache` (zero cross-process IPC).
        // Reuse fields already read by `read_scan_props` when available.
        let (control_type, rect, offscreen, native_hwnd, is_protected_window) = match scan {
            Some(s) => (
                s.control_type,
                s.rect,
                s.offscreen,
                HWND(s.native_hwnd as *mut core::ffi::c_void),
                s.is_protected_window,
            ),
            None => {
                let raw_ct = unsafe { elem.CachedControlType() }.unwrap_or(UIA_CustomControlTypeId);
                let ct = map_control_type(raw_ct);
                let r = unsafe { elem.CachedBoundingRectangle() }
                    .ok()
                    .and_then(|r: RECT| {
                        let sr = ScreenRect::new(r.left, r.top, r.right, r.bottom);
                        if sr.is_empty() { None } else { Some(sr) }
                    });
                let off = unsafe { elem.CachedIsOffscreen() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let h = unsafe { elem.CachedNativeWindowHandle() }.unwrap_or_default();
                (ct, r, off, h, false)
            }
        };

        let uia_cached_class = || {
            unsafe { elem.CachedClassName() }
                .ok()
                .map(|b| decode_bstr_bounded(&b, MAX_DECODE_CLASS_NAME_UNITS))
                .filter(|s| !s.is_empty())
        };
        let class_name = if scan.is_none() {
            resolve_root_class_name(hwnd_class_name(native_hwnd), uia_cached_class())
        } else {
            uia_cached_class()
        };

        let localized_type = unsafe { elem.CachedLocalizedControlType() }
            .ok()
            .map(|b| decode_bstr_bounded(&b, MAX_DECODE_LOCALIZED_UNITS))
            .filter(|s| !s.is_empty());

        let (name, name_raw_truncated) = match unsafe { elem.CachedName() } {
            Ok(b) => {
                match decode_utf16_kept_bounded(&b, MAX_KEPT_NAME_CHARS, MAX_RAW_BSTR_UNITS, false)
                {
                    DecodedField::Complete(s) | DecodedField::ReachedBound { text: s, .. } => {
                        (s, false)
                    }
                    DecodedField::RawLimitTruncated => (String::new(), true),
                }
            }
            Err(_) => (String::new(), false),
        };

        let enabled = unsafe { elem.CachedIsEnabled() }
            .map(|b| b.as_bool())
            .unwrap_or(true);
        let focused = unsafe { elem.CachedHasKeyboardFocus() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let uia_is_password = unsafe { elem.CachedIsPassword() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let edit_es_password = hwnd_has_es_password(native_hwnd, control_type);
        let is_multiline_edit =
            control_type == ControlType::Edit && hwnd_is_multiline_edit(native_hwnd);

        let legacy_state = cached_prop(elem, UIA_LegacyIAccessibleStatePropertyId)
            .as_ref()
            .and_then(variant_u32)
            .unwrap_or(0);

        let is_dialog = cached_prop(elem, UIA_IsDialogPropertyId)
            .as_ref()
            .and_then(variant_bool)
            .unwrap_or(false);

        let read_only = cached_prop(elem, UIA_ValueIsReadOnlyPropertyId)
            .as_ref()
            .and_then(variant_bool)
            .unwrap_or(false);

        let toggle = cached_prop(elem, UIA_ToggleToggleStatePropertyId)
            .as_ref()
            .and_then(variant_i32)
            .and_then(|v| match v {
                x if x == ToggleState_Off.0 => Some(ToggleState::Off),
                x if x == ToggleState_On.0 => Some(ToggleState::On),
                x if x == ToggleState_Indeterminate.0 => Some(ToggleState::Indeterminate),
                _ => None,
            });

        let selected = cached_prop(elem, UIA_SelectionItemIsSelectedPropertyId)
            .as_ref()
            .and_then(variant_bool)
            .unwrap_or(false);

        let expand_collapse = cached_prop(elem, UIA_ExpandCollapseExpandCollapseStatePropertyId)
            .as_ref()
            .and_then(variant_i32)
            .and_then(|v| match v {
                x if x == ExpandCollapseState_Collapsed.0 => Some(ExpandCollapseState::Collapsed),
                x if x == ExpandCollapseState_Expanded.0 => Some(ExpandCollapseState::Expanded),
                x if x == ExpandCollapseState_PartiallyExpanded.0 => {
                    Some(ExpandCollapseState::PartiallyExpanded)
                }
                x if x == ExpandCollapseState_LeafNode.0 => Some(ExpandCollapseState::LeafNode),
                _ => None,
            });

        let vertically_scrollable = cached_prop(elem, UIA_ScrollVerticallyScrollablePropertyId)
            .as_ref()
            .and_then(variant_bool)
            .unwrap_or(false);
        let vertical_percent = cached_prop(elem, UIA_ScrollVerticalScrollPercentPropertyId)
            .as_ref()
            .and_then(variant_f64);
        let vertical_view_size = cached_prop(elem, UIA_ScrollVerticalViewSizePropertyId)
            .as_ref()
            .and_then(variant_f64);
        let horizontally_scrollable = cached_prop(elem, UIA_ScrollHorizontallyScrollablePropertyId)
            .as_ref()
            .and_then(variant_bool)
            .unwrap_or(false);
        let horizontal_view_size = cached_prop(elem, UIA_ScrollHorizontalViewSizePropertyId)
            .as_ref()
            .and_then(variant_f64);

        RawElementProps {
            control_type,
            class_name,
            localized_type,
            name,
            name_raw_truncated,
            native_hwnd: native_hwnd.0 as usize,
            is_protected_window,
            enabled,
            focused,
            offscreen,
            uia_is_password,
            edit_es_password,
            legacy_state,
            rect,
            is_dialog,
            read_only,
            toggle,
            selected,
            expand_collapse,
            is_multiline_edit,
            vertically_scrollable,
            vertical_percent,
            vertical_view_size,
            horizontally_scrollable,
            horizontal_view_size,
        }
    }

    fn read_value_and_range(
        &self,
        elem: &Self::Elem,
        doc_max_kept_chars: Option<usize>,
    ) -> (Option<DecodedField>, Option<RangeValue>) {
        let range_value = cached_prop(elem, UIA_RangeValueValuePropertyId)
            .as_ref()
            .and_then(variant_f64)
            .and_then(|rv_val| {
                let rv_min = cached_prop(elem, UIA_RangeValueMinimumPropertyId)
                    .as_ref()
                    .and_then(variant_f64)?;
                let rv_max = cached_prop(elem, UIA_RangeValueMaximumPropertyId)
                    .as_ref()
                    .and_then(variant_f64)?;
                Some(RangeValue {
                    value: rv_val,
                    min: rv_min,
                    max: rv_max,
                })
            });

        let max_kept = doc_max_kept_chars.unwrap_or(MAX_KEPT_VALUE_CHARS);
        let uia_val = cached_prop(elem, UIA_ValueValuePropertyId)
            .as_ref()
            .and_then(|v| variant_string_kept_bounded(v, max_kept));
        let value = match uia_val {
            Some(DecodedField::RawLimitTruncated) => Some(DecodedField::RawLimitTruncated),
            Some(DecodedField::Complete(s)) if !s.is_empty() => Some(DecodedField::Complete(s)),
            Some(DecodedField::ReachedBound { text, had_more }) => {
                Some(DecodedField::ReachedBound { text, had_more })
            }
            _ => cached_prop(elem, UIA_LegacyIAccessibleValuePropertyId)
                .as_ref()
                .and_then(|v| variant_string_kept_bounded(v, max_kept))
                .and_then(|d| match d {
                    DecodedField::Complete(s) if s.is_empty() => None,
                    other => Some(other),
                }),
        };
        (value, range_value)
    }

    fn read_document_text(&self, elem: &Self::Elem, max_kept_chars: usize) -> Option<DecodedField> {
        if max_kept_chars == 0 {
            return None;
        }
        let limit = i32::try_from(TEXT_PATTERN_MAX_UNITS).unwrap_or(i32::MAX);
        // SAFETY: Strictly read-only `IUIAutomationTextPattern` (`DocumentRange` + bounded `GetText`).
        let pattern: IUIAutomationTextPattern =
            unsafe { elem.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
        // SAFETY: `DocumentRange` returns a read-only text range.
        let range = unsafe { pattern.DocumentRange() }.ok()?;
        // SAFETY: `limit` is always positive (`TEXT_PATTERN_MAX_UNITS = 131,080`, never `-1`).
        let bstr = unsafe { range.GetText(limit) }.ok()?;
        match decode_utf16_kept_bounded(&bstr, max_kept_chars, TEXT_PATTERN_MAX_UNITS, true) {
            DecodedField::Complete(s) if s.is_empty() => None,
            other => Some(other),
        }
    }

    fn has_password_descendant(&self, elem: &Self::Elem) -> Result<bool, TextExtractError> {
        // SAFETY: `FindFirst(TreeScope_Descendants, IsPassword == true)` is a strictly read-only
        // query. When no matching descendant exists, Windows returns `S_OK` with a null interface
        // pointer, which `windows-rs` surfaces as `Err` with `code().is_ok()`.
        match unsafe { elem.FindFirst(TreeScope_Descendants, &self.password_cond) } {
            Ok(_found) => Ok(true),
            Err(e) if e.code().is_ok() => Ok(false),
            Err(e) => {
                let hr = e.code().0;
                if is_timeout_hresult(hr) {
                    Err(TextExtractError::Timeout(format!(
                        "UI Automation timed out while checking password descendants (0x{:08x}).",
                        hr as u32
                    )))
                } else {
                    Err(TextExtractError::UiaUnavailable(format!(
                        "UI Automation failed while checking password descendants (0x{:08x}).",
                        hr as u32
                    )))
                }
            }
        }
    }

    fn root_hwnd_for(&self, hwnd: usize) -> usize {
        if hwnd == 0 {
            0
        } else {
            top_level_ancestor(HWND(hwnd as *mut core::ffi::c_void)).0 as usize
        }
    }

    fn is_root_hwnd_protected(&self, root_hwnd: usize) -> bool {
        if root_hwnd == 0 {
            false
        } else {
            is_window_protected(HWND(root_hwnd as *mut core::ffi::c_void))
        }
    }

    fn direct_children(
        &self,
        elem: &Self::Elem,
        children_already_cached: bool,
        max_raw: usize,
        deadline: Instant,
    ) -> Result<DirectChildren<Self::Elem>, TextExtractError> {
        let refreshed = if children_already_cached {
            elem.clone()
        } else {
            // SAFETY: `BuildUpdatedCache` fetches direct control-view children and their
            // allowlisted properties in one container-batched IPC.
            match unsafe { elem.BuildUpdatedCache(&self.child_cache_req) } {
                Ok(updated) => updated,
                Err(e) => {
                    let hr = e.code().0;
                    if is_timeout_hresult(hr) {
                        return Err(TextExtractError::Timeout(format!(
                            "UI Automation timed out while reading child elements (0x{:08x}).",
                            hr as u32
                        )));
                    }
                    return Err(TextExtractError::UiaUnavailable(format!(
                        "UI Automation failed while reading child elements (0x{:08x}).",
                        hr as u32
                    )));
                }
            }
        };

        // SAFETY: `GetCachedChildren` reads the local child array populated above. When an
        // element has zero children, Windows returns `S_OK` with a null interface pointer, which
        // `windows-rs` surfaces as `Err` with `code().is_ok()`.
        let children_arr = match unsafe { refreshed.GetCachedChildren() } {
            Ok(arr) => arr,
            Err(e) if e.code().is_ok() => {
                return Ok(DirectChildren {
                    elems: Vec::new(),
                    omitted_raw: 0,
                    failed_reads: 0,
                });
            }
            Err(e) => {
                return Err(TextExtractError::UiaUnavailable(format!(
                    "UI Automation could not access cached children (0x{:08x}).",
                    e.code().0 as u32
                )));
            }
        };
        // SAFETY: `Length` reads the local cached array length.
        let len = unsafe { children_arr.Length() }
            .map_err(|e| {
                TextExtractError::UiaUnavailable(format!(
                    "UI Automation cached child length failed (0x{:08x}).",
                    e.code().0 as u32
                ))
            })?
            .max(0) as usize;
        let take = len.min(max_raw);
        let mut out = Vec::with_capacity(take);
        let mut scanned = 0usize;
        let mut failed_reads = 0usize;
        for i in 0..take {
            if (i & 63) == 0 && Instant::now() >= deadline {
                break;
            }
            scanned = i + 1;
            // SAFETY: `i < len` is in bounds of `children_arr`.
            match unsafe { children_arr.GetElement(i as i32) } {
                Ok(child) => out.push(child),
                Err(_) => failed_reads = failed_reads.saturating_add(1),
            }
        }
        Ok(DirectChildren {
            elems: out,
            omitted_raw: len.saturating_sub(scanned),
            failed_reads,
        })
    }
}

pub(crate) struct UiaRequest {
    pub hwnd_raw: usize,
    pub window_title: String,
    pub geometry: CaptureGeometry,
    pub caps: FormatCaps,
    pub deadline: Instant,
    pub reply: mpsc::Sender<Result<UiaWalkOutcome, TextExtractError>>,
}

type WorkerSpawner = Box<dyn Fn() -> Result<UiaWorkerHandle, TextExtractError> + Send>;

pub(crate) struct UiaWorkerHandle {
    tx: mpsc::Sender<UiaRequest>,
    join: Option<thread::JoinHandle<()>>,
}

impl UiaWorkerHandle {
    fn shutdown(mut self) {
        drop(self.tx);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }

    /// Detaches a timed-out worker without blocking on `join`, returning its handle so the
    /// watchdog can track whether it is still stuck via `is_finished()`.
    fn abandon(mut self) -> Option<thread::JoinHandle<()>> {
        let join = self.join.take();
        drop(self.tx);
        join
    }
}

fn spawn_com_uia_worker() -> Result<UiaWorkerHandle, TextExtractError> {
    let (tx, rx) = mpsc::channel::<UiaRequest>();
    let join = thread::Builder::new()
        .name("Screenz uia".into())
        .spawn(move || {
            let _mta = RoMta::enter();
            let session = ComUiaSession::new();
            while let Ok(req) = rx.recv() {
                let res = match &session {
                    Ok(s) => walk_tree_detailed(
                        s,
                        req.hwnd_raw,
                        &req.window_title,
                        req.geometry,
                        req.caps,
                        req.deadline,
                    ),
                    Err(e) => Err(TextExtractError::UiaUnavailable(format!(
                        "UI Automation could not initialize (0x{:08x}).",
                        e.code().0 as u32
                    ))),
                };
                if req.reply.send(res).is_err() {
                    // Caller watchdog timed out and detached this worker; exit cleanly.
                    break;
                }
            }
        })
        .map_err(|e| {
            TextExtractError::UiaUnavailable(format!(
                "Cannot start UI Automation worker thread: {e}"
            ))
        })?;
    Ok(UiaWorkerHandle {
        tx,
        join: Some(join),
    })
}

/// Watchdog wrapper around a single UIA worker thread with a fixed stuck-thread cap.
///
/// Only workers that are still unfinished (`!is_finished()`) count toward the refusal cap;
/// workers that finish later are reaped cleanly.
pub(crate) struct UiaWatchdog {
    worker: Option<UiaWorkerHandle>,
    abandoned: Vec<thread::JoinHandle<()>>,
    max_abandoned: usize,
    walk_timeout: Duration,
    watchdog_timeout: Duration,
    spawner: WorkerSpawner,
}

impl UiaWatchdog {
    fn new_com(walk_timeout: Duration, watchdog_timeout: Duration) -> Self {
        Self {
            worker: None,
            abandoned: Vec::new(),
            max_abandoned: MAX_ABANDONED_UIA_WORKERS,
            walk_timeout,
            watchdog_timeout,
            spawner: Box::new(spawn_com_uia_worker),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_spawner(
        walk_timeout: Duration,
        watchdog_timeout: Duration,
        max_abandoned: usize,
        spawner: WorkerSpawner,
    ) -> Self {
        Self {
            worker: None,
            abandoned: Vec::new(),
            max_abandoned,
            walk_timeout,
            watchdog_timeout,
            spawner,
        }
    }

    fn reap_finished(&mut self) {
        let mut still_running = Vec::with_capacity(self.abandoned.len());
        for handle in self.abandoned.drain(..) {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                still_running.push(handle);
            }
        }
        self.abandoned = still_running;
    }

    pub(crate) fn abandoned_count(&self) -> usize {
        self.abandoned.iter().filter(|h| !h.is_finished()).count()
    }

    pub(crate) fn is_refused(&self) -> bool {
        self.abandoned_count() >= self.max_abandoned
    }

    pub(crate) fn run(
        &mut self,
        hwnd_raw: usize,
        window_title: &str,
        geometry: CaptureGeometry,
        caps: FormatCaps,
    ) -> Result<UiaWalkOutcome, TextExtractError> {
        self.run_with_timeout(hwnd_raw, window_title, geometry, caps, self.walk_timeout)
    }

    pub(crate) fn run_with_timeout(
        &mut self,
        hwnd_raw: usize,
        window_title: &str,
        geometry: CaptureGeometry,
        caps: FormatCaps,
        walk_timeout: Duration,
    ) -> Result<UiaWalkOutcome, TextExtractError> {
        self.reap_finished();
        if self.is_refused() {
            return Err(TextExtractError::UiaUnavailable(
                "UI Automation is disabled for this process after repeated unresponsive target windows; use OCR mode instead.".into(),
            ));
        }

        if self.worker.is_none() {
            self.worker = Some((self.spawner)()?);
        }

        let effective_walk = walk_timeout.min(self.walk_timeout);
        let grace = self.watchdog_timeout.saturating_sub(self.walk_timeout);
        let effective_watchdog = effective_walk
            .saturating_add(grace)
            .min(self.watchdog_timeout);
        let deadline = Instant::now() + effective_walk;
        let (reply_tx, reply_rx) = mpsc::channel();
        let req = UiaRequest {
            hwnd_raw,
            window_title: window_title.to_string(),
            geometry,
            caps,
            deadline,
            reply: reply_tx,
        };

        let send_ok = self.worker.as_ref().is_some_and(|w| w.tx.send(req).is_ok());
        if !send_ok {
            if let Some(w) = self.worker.take() {
                w.shutdown();
            }
            return Err(TextExtractError::UiaUnavailable(
                "UI Automation worker stopped unexpectedly.".into(),
            ));
        }

        match reply_rx.recv_timeout(effective_watchdog) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(w) = self.worker.take()
                    && let Some(h) = w.abandon()
                {
                    self.abandoned.push(h);
                }
                Err(TextExtractError::Timeout(format!(
                    "UI Automation timed out after {} ms.",
                    effective_watchdog.as_millis()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(w) = self.worker.take() {
                    w.shutdown();
                }
                Err(TextExtractError::UiaUnavailable(
                    "UI Automation worker disconnected.".into(),
                ))
            }
        }
    }
}

impl Drop for UiaWatchdog {
    fn drop(&mut self) {
        if let Some(w) = self.worker.take() {
            w.shutdown();
        }
        self.reap_finished();
    }
}

pub(crate) struct OcrRequest {
    pub image: Bgra8Image,
    pub budget: OcrBudget,
    pub reply: mpsc::Sender<OcrWorkerResult>,
}

pub(crate) enum OcrWorkerResult {
    Ok(screenz_core::ocr::OcrDocument),
    Unavailable(OcrAvailability),
    Failed(String),
}

type OcrWorkerSpawner = Box<dyn Fn() -> Result<OcrWorkerHandle, TextExtractError> + Send>;

pub(crate) struct OcrWorkerHandle {
    pub tx: mpsc::Sender<OcrRequest>,
    pub join: Option<thread::JoinHandle<()>>,
}

impl OcrWorkerHandle {
    fn shutdown(mut self) {
        let (dummy_tx, _) = mpsc::channel();
        let old_tx = std::mem::replace(&mut self.tx, dummy_tx);
        drop(old_tx);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }

    fn abandon(mut self) -> Option<thread::JoinHandle<()>> {
        let join = self.join.take();
        let (dummy_tx, _) = mpsc::channel();
        let old_tx = std::mem::replace(&mut self.tx, dummy_tx);
        drop(old_tx);
        join
    }
}

impl Drop for OcrWorkerHandle {
    fn drop(&mut self) {
        let (dummy_tx, _) = mpsc::channel();
        let old_tx = std::mem::replace(&mut self.tx, dummy_tx);
        drop(old_tx);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn spawn_win_ocr_worker() -> Result<OcrWorkerHandle, TextExtractError> {
    let (tx, rx) = mpsc::channel::<OcrRequest>();
    let join = thread::Builder::new()
        .name("Screenz agent ocr".into())
        .spawn(move || {
            let _mta = RoMta::enter();
            let mut engine: Option<Result<WinOcrEngine, OcrAvailability>> = None;
            while let Ok(req) = rx.recv() {
                let eng = engine.get_or_insert_with(WinOcrEngine::open);
                let res = match eng {
                    Ok(e) => {
                        match e.recognize_image(&req.image, req.budget, || StepControl::Continue) {
                            Ok(RecognizeOutcome::Done(doc)) => OcrWorkerResult::Ok(doc),
                            Ok(RecognizeOutcome::PausedDrop | RecognizeOutcome::Stopped) => {
                                OcrWorkerResult::Failed("Windows OCR was interrupted.".into())
                            }
                            Err(err) => OcrWorkerResult::Failed(format!(
                                "Windows OCR failed at {} (0x{:08x}).",
                                err.stage.as_str(),
                                err.hr as u32
                            )),
                        }
                    }
                    Err(avail) => OcrWorkerResult::Unavailable(*avail),
                };
                if req.reply.send(res).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| TextExtractError::OcrFailed(format!("Cannot start OCR worker thread: {e}")))?;
    Ok(OcrWorkerHandle {
        tx,
        join: Some(join),
    })
}

pub(crate) struct OcrWatchdog {
    worker: Option<OcrWorkerHandle>,
    abandoned: Vec<thread::JoinHandle<()>>,
    max_abandoned: usize,
    watchdog_timeout: Duration,
    spawner: OcrWorkerSpawner,
}

impl OcrWatchdog {
    fn new_win(watchdog_timeout: Duration) -> Self {
        Self {
            worker: None,
            abandoned: Vec::new(),
            max_abandoned: MAX_ABANDONED_OCR_WORKERS,
            watchdog_timeout,
            spawner: Box::new(spawn_win_ocr_worker),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_spawner(
        watchdog_timeout: Duration,
        max_abandoned: usize,
        spawner: OcrWorkerSpawner,
    ) -> Self {
        Self {
            worker: None,
            abandoned: Vec::new(),
            max_abandoned,
            watchdog_timeout,
            spawner,
        }
    }

    fn reap_finished(&mut self) {
        let mut still_running = Vec::with_capacity(self.abandoned.len());
        for handle in self.abandoned.drain(..) {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                still_running.push(handle);
            }
        }
        self.abandoned = still_running;
    }

    pub(crate) fn abandoned_count(&self) -> usize {
        self.abandoned.iter().filter(|h| !h.is_finished()).count()
    }

    pub(crate) fn is_refused(&self) -> bool {
        self.abandoned_count() >= self.max_abandoned
    }

    pub(crate) fn run(
        &mut self,
        image: Bgra8Image,
        budget: OcrBudget,
    ) -> Result<OcrWorkerResult, TextExtractError> {
        self.reap_finished();
        if self.is_refused() {
            return Err(TextExtractError::OcrFailed(
                "Local Windows OCR is disabled for this process after repeated unresponsive OCR calls.".into(),
            ));
        }

        if self.worker.is_none() {
            self.worker = Some((self.spawner)()?);
        }

        let (reply_tx, reply_rx) = mpsc::channel();
        let req = OcrRequest {
            image,
            budget,
            reply: reply_tx,
        };
        let send_ok = self.worker.as_ref().is_some_and(|w| w.tx.send(req).is_ok());
        if !send_ok {
            if let Some(w) = self.worker.take() {
                w.shutdown();
            }
            return Err(TextExtractError::OcrFailed(
                "Windows OCR worker ended unexpectedly.".into(),
            ));
        }

        match reply_rx.recv_timeout(self.watchdog_timeout) {
            Ok(res) => Ok(res),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(w) = self.worker.take()
                    && let Some(h) = w.abandon()
                {
                    self.abandoned.push(h);
                }
                Err(TextExtractError::Timeout("Windows OCR timed out.".into()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(w) = self.worker.take() {
                    w.shutdown();
                }
                Err(TextExtractError::OcrFailed(
                    "Windows OCR worker ended unexpectedly.".into(),
                ))
            }
        }
    }
}

impl Drop for OcrWatchdog {
    fn drop(&mut self) {
        if let Some(w) = self.worker.take() {
            w.shutdown();
        }
        self.reap_finished();
    }
}

/// Reusable UIA + Windows OCR worker pool.
///
/// Keeps one warm COM MTA worker for UIA and a separate warm WinRT MTA worker for OCR so a
/// hung UIA provider never blocks OCR fallback. Once `MAX_ABANDONED_UIA_WORKERS` UIA threads
/// remain stuck past the watchdog, UIA text is refused while OCR keeps working.
pub struct TextExtractor {
    uia: UiaWatchdog,
    ocr: OcrWatchdog,
    ocr_budget: OcrBudget,
}

impl Default for TextExtractor {
    fn default() -> Self {
        Self::new()
    }
}

fn ocr_geometry_for_image(
    base: CaptureGeometry,
    image: &Bgra8Image,
    captured_origin: Option<[i32; 2]>,
) -> CaptureGeometry {
    let w = image.width();
    let h = image.height();
    let origin = captured_origin.unwrap_or(base.origin);
    let overview_size = if base.overview_size == base.source_size {
        [w, h]
    } else {
        base.overview_size
    };
    CaptureGeometry::new(origin, [w, h], overview_size)
}

impl TextExtractor {
    pub fn new() -> Self {
        Self {
            uia: UiaWatchdog::new_com(UIA_WALK_TIMEOUT, UIA_WATCHDOG_TIMEOUT),
            ocr: OcrWatchdog::new_win(INTERACTIVE_OCR_WATCHDOG_TIMEOUT),
            ocr_budget: OcrBudget {
                max_pixels: INTERACTIVE_OCR_MAX_PIXELS,
                max_time: INTERACTIVE_OCR_MAX_TIME,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn new_with_watchdogs(uia: UiaWatchdog, ocr: OcrWatchdog) -> Self {
        Self {
            uia,
            ocr,
            ocr_budget: OcrBudget {
                max_pixels: INTERACTIVE_OCR_MAX_PIXELS,
                max_time: INTERACTIVE_OCR_MAX_TIME,
            },
        }
    }

    /// Number of currently stuck UIA worker threads accrued by this extractor.
    pub fn abandoned_uia_workers(&self) -> usize {
        self.uia.abandoned_count()
    }

    /// Returns `true` when UIA is disabled because `MAX_ABANDONED_UIA_WORKERS` threads are stuck.
    pub fn is_uia_refused(&self) -> bool {
        self.uia.is_refused()
    }

    /// Runs a UIA walk and, ONLY when a Chromium-family window returned no web page content,
    /// performs short read-only retries within `BROWSER_RETRY_MAX_EXTRA_TIME` (1,200 ms) while
    /// preserving the watchdog and protection invariants.
    fn run_uia_with_browser_retry<P>(
        &mut self,
        hwnd_raw: usize,
        window_title: &str,
        geometry: CaptureGeometry,
        caps: FormatCaps,
        recheck_protected: &P,
    ) -> Result<UiaWalkOutcome, TextExtractError>
    where
        P: Fn() -> bool,
    {
        let mut outcome = self.uia.run(hwnd_raw, window_title, geometry, caps)?;
        if !outcome.browser_content_missing {
            return Ok(outcome);
        }

        let extra_deadline = Instant::now() + BROWSER_RETRY_MAX_EXTRA_TIME;
        for wait in BROWSER_RETRY_WAITS {
            let remaining = extra_deadline.saturating_duration_since(Instant::now());
            if remaining <= BROWSER_RETRY_MIN_WALK_ROOM {
                break;
            }
            let sleep_dur = wait.min(remaining.saturating_sub(BROWSER_RETRY_MIN_WALK_ROOM));
            if sleep_dur.is_zero() {
                break;
            }
            thread::sleep(sleep_dur);
            if recheck_protected() {
                return Err(TextExtractError::ProtectedWindow(
                    "Target window is protected against screen capture (display affinity is set)."
                        .into(),
                ));
            }
            let walk_budget = extra_deadline.saturating_duration_since(Instant::now());
            if walk_budget.is_zero() {
                break;
            }
            match self
                .uia
                .run_with_timeout(hwnd_raw, window_title, geometry, caps, walk_budget)
            {
                Ok(next) => {
                    let ready = !next.browser_content_missing;
                    outcome = next;
                    if ready {
                        if outcome.snapshot.upstream_truncation_reason
                            == Some(TruncationReason::Timeout)
                        {
                            if recheck_protected() {
                                return Err(TextExtractError::ProtectedWindow(
                                    "Target window is protected against screen capture (display affinity is set)."
                                        .into(),
                                ));
                            }
                            match self.uia.run(hwnd_raw, window_title, geometry, caps) {
                                Ok(full) => return Ok(full),
                                Err(err @ TextExtractError::ProtectedWindow(_))
                                | Err(err @ TextExtractError::InvalidWindow(_))
                                | Err(err @ TextExtractError::ElevatedWindow(_)) => {
                                    return Err(err);
                                }
                                Err(_) => return Ok(outcome),
                            }
                        }
                        return Ok(outcome);
                    }
                }
                Err(err @ TextExtractError::ProtectedWindow(_))
                | Err(err @ TextExtractError::InvalidWindow(_))
                | Err(err @ TextExtractError::ElevatedWindow(_)) => return Err(err),
                Err(
                    TextExtractError::Timeout(_)
                    | TextExtractError::UiaUnavailable(_)
                    | TextExtractError::OcrFailed(_),
                ) => {
                    break;
                }
            }
        }
        Ok(outcome)
    }

    /// Extracts the raw UIA [`TextSnapshot`] for `hwnd` under the wall-clock watchdog.
    pub fn extract_uia_snapshot(
        &mut self,
        hwnd: HWND,
        window_title: &str,
        geometry: CaptureGeometry,
    ) -> Result<TextSnapshot, TextExtractError> {
        let pre = check_window_preconditions(hwnd)?;
        self.extract_uia_snapshot_with_guard(hwnd.0 as usize, pre, window_title, geometry, || {
            is_window_protected(hwnd)
        })
    }

    pub(crate) fn extract_uia_snapshot_with_guard<P>(
        &mut self,
        hwnd_raw: usize,
        pre: WindowPrecheck,
        window_title: &str,
        geometry: CaptureGeometry,
        recheck_protected: P,
    ) -> Result<TextSnapshot, TextExtractError>
    where
        P: Fn() -> bool,
    {
        if pre.elevated {
            return Err(TextExtractError::ElevatedWindow(
                "Target window is elevated and cannot be read with UI Automation from a standard user process.".into(),
            ));
        }
        let mut outcome = self.run_uia_with_browser_retry(
            hwnd_raw,
            window_title,
            geometry,
            FormatCaps::default(),
            &recheck_protected,
        )?;
        if outcome.browser_content_missing {
            outcome
                .snapshot
                .notes
                .push(BROWSER_CONTENT_NOT_READY_NOTE.into());
        }
        if recheck_protected() {
            return Err(TextExtractError::ProtectedWindow(
                "Target window is protected against screen capture (display affinity is set)."
                    .into(),
            ));
        }
        Ok(outcome.snapshot)
    }

    fn run_ocr_formatted(
        &mut self,
        label: &str,
        geometry: CaptureGeometry,
        image: &Bgra8Image,
        note: Option<&str>,
        format: TextFormat,
    ) -> Result<FormattedText, TextExtractError> {
        match self.ocr.run(image.clone(), self.ocr_budget)? {
            OcrWorkerResult::Ok(doc) => Ok(format_ocr_document_with_format(
                &doc, label, geometry, note, format,
            )),
            OcrWorkerResult::Unavailable(avail) => {
                let diag = match avail {
                    OcrAvailability::NoLanguage => {
                        "local Windows OCR unavailable: no Windows OCR language pack is installed"
                    }
                    _ => "local Windows OCR unavailable on this system",
                };
                let full_note = match note {
                    Some(prefix) => format!("{prefix}; {diag}"),
                    None => diag.to_string(),
                };
                let snap =
                    TextSnapshot::empty(TextSource::None, label, geometry).with_note(full_note);
                Ok(format_snapshot_with_format(&snap, format))
            }
            OcrWorkerResult::Failed(msg) => Err(TextExtractError::OcrFailed(msg)),
        }
    }

    /// Runs local Windows OCR directly on already-captured pixels (used for `--region`,
    /// `--monitor`, and explicit `ocr` mode).
    pub fn extract_pixels_ocr(
        &mut self,
        label: &str,
        geometry: CaptureGeometry,
        image: &Bgra8Image,
        note: Option<&str>,
        fallback_reason: Option<String>,
    ) -> Result<TextExtraction, TextExtractError> {
        self.extract_pixels_ocr_with_format(
            label,
            geometry,
            image,
            note,
            fallback_reason,
            TextFormat::Elements,
        )
    }

    /// Runs local Windows OCR directly on already-captured pixels using the requested [`TextFormat`].
    pub fn extract_pixels_ocr_with_format(
        &mut self,
        label: &str,
        geometry: CaptureGeometry,
        image: &Bgra8Image,
        note: Option<&str>,
        fallback_reason: Option<String>,
        format: TextFormat,
    ) -> Result<TextExtraction, TextExtractError> {
        let t0 = Instant::now();
        let ocr_geom = ocr_geometry_for_image(geometry, image, None);
        let formatted = self.run_ocr_formatted(label, ocr_geom, image, note, format)?;
        Ok(TextExtraction {
            formatted,
            geometry: ocr_geom,
            fallback_reason,
            elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }

    /// Extracts text and control states for `hwnd` using `mode`, enforcing display-affinity
    /// fail-closed protection, elevation rules, and automatic OCR fallback on stub trees or
    /// UIA timeouts/failures in `TextMode::Auto`.
    ///
    /// `capture_pixels` is invoked only if `image` is `None` and OCR is actually needed.
    pub fn extract_window_text<F>(
        &mut self,
        hwnd: HWND,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        capture_pixels: F,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
    {
        self.extract_window_text_with_format(
            hwnd,
            window_title,
            geometry,
            image,
            mode,
            TextFormat::Elements,
            capture_pixels,
        )
    }

    /// Extracts text and control states for `hwnd` using `mode` and the requested [`TextFormat`].
    #[allow(clippy::too_many_arguments)]
    pub fn extract_window_text_with_format<F>(
        &mut self,
        hwnd: HWND,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        format: TextFormat,
        capture_pixels: F,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
    {
        let pre = check_window_preconditions(hwnd)?;
        self.extract_window_text_with_precheck_and_guard_format(
            hwnd.0 as usize,
            pre,
            window_title,
            geometry,
            image,
            mode,
            format,
            capture_pixels,
            || is_window_protected(hwnd),
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extract_window_text_with_precheck<F>(
        &mut self,
        hwnd_raw: usize,
        pre: WindowPrecheck,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        capture_pixels: F,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
    {
        self.extract_window_text_with_precheck_and_guard_format(
            hwnd_raw,
            pre,
            window_title,
            geometry,
            image,
            mode,
            TextFormat::Elements,
            capture_pixels,
            || false,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extract_window_text_with_precheck_and_format<F>(
        &mut self,
        hwnd_raw: usize,
        pre: WindowPrecheck,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        format: TextFormat,
        capture_pixels: F,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
    {
        self.extract_window_text_with_precheck_and_guard_format(
            hwnd_raw,
            pre,
            window_title,
            geometry,
            image,
            mode,
            format,
            capture_pixels,
            || false,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extract_window_text_with_precheck_and_guard<F, P>(
        &mut self,
        hwnd_raw: usize,
        pre: WindowPrecheck,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        capture_pixels: F,
        recheck_protected: P,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
        P: Fn() -> bool,
    {
        self.extract_window_text_with_precheck_and_guard_format(
            hwnd_raw,
            pre,
            window_title,
            geometry,
            image,
            mode,
            TextFormat::Elements,
            capture_pixels,
            recheck_protected,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extract_window_text_with_precheck_and_guard_format<F, P>(
        &mut self,
        hwnd_raw: usize,
        pre: WindowPrecheck,
        window_title: &str,
        geometry: CaptureGeometry,
        image: Option<&Bgra8Image>,
        mode: TextMode,
        format: TextFormat,
        capture_pixels: F,
        recheck_protected: P,
    ) -> Result<TextExtraction, TextExtractError>
    where
        F: FnOnce() -> Result<CapturedPixels, String>,
        P: Fn() -> bool,
    {
        let t0 = Instant::now();

        match mode {
            TextMode::Ocr => {
                let owned;
                let (pixels, cap_origin) = match image {
                    Some(img) => (img, None),
                    None => {
                        owned = capture_pixels().map_err(TextExtractError::OcrFailed)?;
                        (&owned.image, owned.origin)
                    }
                };
                let ocr_geom = ocr_geometry_for_image(geometry, pixels, cap_origin);
                let formatted = self.run_ocr_formatted(
                    window_title,
                    ocr_geom,
                    pixels,
                    Some("extracted via local Windows OCR (control states unavailable)"),
                    format,
                )?;
                Ok(TextExtraction {
                    formatted,
                    geometry: ocr_geom,
                    fallback_reason: None,
                    elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                })
            }
            TextMode::Uia => {
                if pre.elevated {
                    return Err(TextExtractError::ElevatedWindow(
                        "Target window is elevated and cannot be read with UI Automation from a standard user process.".into(),
                    ));
                }
                let mut outcome = self.run_uia_with_browser_retry(
                    hwnd_raw,
                    window_title,
                    geometry,
                    FormatCaps::default(),
                    &recheck_protected,
                )?;
                if outcome.browser_content_missing {
                    outcome
                        .snapshot
                        .notes
                        .push(BROWSER_CONTENT_NOT_READY_NOTE.into());
                }
                let formatted = format_snapshot_with_format(&outcome.snapshot, format);
                if recheck_protected() {
                    return Err(TextExtractError::ProtectedWindow(
                        "Target window is protected against screen capture (display affinity is set)."
                            .into(),
                    ));
                }
                Ok(TextExtraction {
                    formatted,
                    geometry,
                    fallback_reason: None,
                    elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                })
            }
            TextMode::Auto => {
                if pre.elevated {
                    let owned;
                    let (pixels, cap_origin) = match image {
                        Some(img) => (img, None),
                        None => {
                            owned = capture_pixels().map_err(TextExtractError::ElevatedWindow)?;
                            (&owned.image, owned.origin)
                        }
                    };
                    let ocr_geom = ocr_geometry_for_image(geometry, pixels, cap_origin);
                    let formatted = self.run_ocr_formatted(
                        window_title,
                        ocr_geom,
                        pixels,
                        Some("target window is elevated; fell back to local Windows OCR (control states unavailable)"),
                        format,
                    )?;
                    return Ok(TextExtraction {
                        formatted,
                        geometry: ocr_geom,
                        fallback_reason: Some("elevated_target".into()),
                        elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                    });
                }

                match self.run_uia_with_browser_retry(
                    hwnd_raw,
                    window_title,
                    geometry,
                    FormatCaps::default(),
                    &recheck_protected,
                ) {
                    Ok(outcome) => {
                        let mut snap = outcome.snapshot;
                        // Decide stub-tree / OCR fallback from the elements-form result before
                        // any rows step so TextFormat never changes source selection in auto mode.
                        let elements_formatted = format_snapshot(&snap);
                        let is_stub = elements_formatted.is_stub_tree(geometry.source_size);
                        if outcome.browser_content_missing && !outcome.top_is_chromium && !is_stub {
                            snap.notes.push(BROWSER_CONTENT_NOT_READY_NOTE.into());
                            if recheck_protected() {
                                return Err(TextExtractError::ProtectedWindow(
                                    "Target window is protected against screen capture (display affinity is set)."
                                        .into(),
                                ));
                            }
                            return Ok(TextExtraction {
                                formatted: format_snapshot_with_format(&snap, format),
                                geometry,
                                fallback_reason: None,
                                elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                            });
                        }
                        let is_stub_fallback;
                        let fallback_trigger = if outcome.browser_content_missing {
                            is_stub_fallback = !outcome.top_is_chromium;
                            Some((
                                BROWSER_CONTENT_NOT_READY_REASON,
                                format!(
                                    "{BROWSER_CONTENT_NOT_READY_NOTE}; fell back to local Windows OCR (control states unavailable)"
                                ),
                                BROWSER_CONTENT_NOT_READY_NOTE.to_string(),
                            ))
                        } else if is_stub {
                            is_stub_fallback = true;
                            Some((
                                "uia_stub_tree",
                                format!(
                                    "UIA returned {} element{} (stub tree); fell back to local Windows OCR (control states unavailable)",
                                    elements_formatted.elements,
                                    if elements_formatted.elements == 1 {
                                        ""
                                    } else {
                                        "s"
                                    }
                                ),
                                "UIA returned sparse tree".to_string(),
                            ))
                        } else {
                            is_stub_fallback = false;
                            None
                        };
                        let Some((fallback_reason, note, uia_prefix)) = fallback_trigger else {
                            if recheck_protected() {
                                return Err(TextExtractError::ProtectedWindow(
                                    "Target window is protected against screen capture (display affinity is set)."
                                        .into(),
                                ));
                            }
                            let formatted = if format == TextFormat::Elements {
                                elements_formatted
                            } else {
                                format_snapshot_with_format(&snap, format)
                            };
                            return Ok(TextExtraction {
                                formatted,
                                geometry,
                                fallback_reason: None,
                                elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                            });
                        };
                        // Re-check display affinity BEFORE capturing pixels or running OCR so a
                        // window that became protected during the walk or retries fails closed.
                        if recheck_protected() {
                            return Err(TextExtractError::ProtectedWindow(
                                "Target window is protected against screen capture (display affinity is set)."
                                    .into(),
                            ));
                        }
                        // Re-check display affinity immediately before returning the UIA fallback
                        // snapshot after a failed or refused OCR attempt; protected = zero text.
                        let return_uia_fallback = |snap: TextSnapshot| {
                            if recheck_protected() {
                                return Err(TextExtractError::ProtectedWindow(
                                    "Target window is protected against screen capture (display affinity is set)."
                                        .into(),
                                ));
                            }
                            Ok(TextExtraction {
                                formatted: format_snapshot_with_format(&snap, format),
                                geometry,
                                fallback_reason: None,
                                elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                            })
                        };
                        // Keep the UIA snapshot until OCR actually succeeds; if pixel capture or
                        // OCR is unavailable, fails, or times out, return the UIA result with a note.
                        let owned;
                        let (pixels, cap_origin) = match image {
                            Some(img) => (img, None),
                            None => match capture_pixels() {
                                Ok(cap) => {
                                    owned = cap;
                                    (&owned.image, owned.origin)
                                }
                                Err(_) => {
                                    snap.notes.push(format!(
                                        "{uia_prefix}; OCR fallback tried and failed (pixel capture unavailable); returning UIA result"
                                    ));
                                    return return_uia_fallback(snap);
                                }
                            },
                        };
                        let ocr_geom = ocr_geometry_for_image(geometry, pixels, cap_origin);
                        match self.ocr.run(pixels.clone(), self.ocr_budget) {
                            Ok(OcrWorkerResult::Ok(doc)) => {
                                let ocr_snap = ocr_document_to_snapshot(
                                    &doc,
                                    window_title,
                                    ocr_geom,
                                    Some(&note),
                                );
                                if is_stub_fallback
                                    && count_ocr_non_whitespace_chars(&ocr_snap)
                                        < count_uia_non_whitespace_chars(&snap)
                                {
                                    if outcome.browser_content_missing {
                                        snap.notes.push(BROWSER_CONTENT_NOT_READY_NOTE.into());
                                    }
                                    snap.notes.push(OCR_LESS_TEXT_KEPT_UIA_NOTE.into());
                                    return return_uia_fallback(snap);
                                }
                                if recheck_protected() {
                                    return Err(TextExtractError::ProtectedWindow(
                                        "Target window is protected against screen capture (display affinity is set)."
                                            .into(),
                                    ));
                                }
                                Ok(TextExtraction {
                                    formatted: format_snapshot_with_format(&ocr_snap, format),
                                    geometry: ocr_geom,
                                    fallback_reason: Some(fallback_reason.into()),
                                    elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128)
                                        as u64,
                                })
                            }
                            Ok(OcrWorkerResult::Unavailable(avail)) => {
                                let diag = match avail {
                                    OcrAvailability::NoLanguage => {
                                        "no Windows OCR language pack is installed"
                                    }
                                    _ => "local Windows OCR is unavailable on this system",
                                };
                                snap.notes.push(format!(
                                    "{uia_prefix}; OCR fallback tried and unavailable ({diag}); returning UIA result"
                                ));
                                return_uia_fallback(snap)
                            }
                            Ok(OcrWorkerResult::Failed(_))
                            | Err(TextExtractError::OcrFailed(_)) => {
                                snap.notes.push(format!(
                                    "{uia_prefix}; OCR fallback tried and failed; returning UIA result"
                                ));
                                return_uia_fallback(snap)
                            }
                            Err(TextExtractError::Timeout(_)) => {
                                snap.notes.push(format!(
                                    "{uia_prefix}; OCR fallback tried and timed out; returning UIA result"
                                ));
                                return_uia_fallback(snap)
                            }
                            Err(_) => {
                                snap.notes.push(format!(
                                    "{uia_prefix}; OCR fallback tried and failed; returning UIA result"
                                ));
                                return_uia_fallback(snap)
                            }
                        }
                    }
                    Err(TextExtractError::ProtectedWindow(msg)) => {
                        Err(TextExtractError::ProtectedWindow(msg))
                    }
                    Err(TextExtractError::InvalidWindow(msg)) => {
                        Err(TextExtractError::InvalidWindow(msg))
                    }
                    Err(err) => {
                        let (reason, note) = match err {
                            TextExtractError::ElevatedWindow(_) => (
                                "elevated_target",
                                "target window is elevated; fell back to local Windows OCR (control states unavailable)",
                            ),
                            TextExtractError::Timeout(_) => (
                                "uia_timeout",
                                "UI Automation timed out; fell back to local Windows OCR (control states unavailable)",
                            ),
                            _ => (
                                "uia_error",
                                "UI Automation failed; fell back to local Windows OCR (control states unavailable)",
                            ),
                        };
                        if recheck_protected() {
                            return Err(TextExtractError::ProtectedWindow(
                                "Target window is protected against screen capture (display affinity is set)."
                                    .into(),
                            ));
                        }
                        let owned;
                        let (pixels, cap_origin) = match image {
                            Some(img) => (img, None),
                            None => {
                                owned = capture_pixels().map_err(TextExtractError::OcrFailed)?;
                                (&owned.image, owned.origin)
                            }
                        };
                        let ocr_geom = ocr_geometry_for_image(geometry, pixels, cap_origin);
                        let ocr_formatted = self.run_ocr_formatted(
                            window_title,
                            ocr_geom,
                            pixels,
                            Some(note),
                            format,
                        )?;
                        if recheck_protected() {
                            return Err(TextExtractError::ProtectedWindow(
                                "Target window is protected against screen capture (display affinity is set)."
                                    .into(),
                            ));
                        }
                        Ok(TextExtraction {
                            formatted: ocr_formatted,
                            geometry: ocr_geom,
                            fallback_reason: Some(reason.into()),
                            elapsed_ms: t0.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        })
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "uia_walk_tests.rs"]
mod walk_tests;
