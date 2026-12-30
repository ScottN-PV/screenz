//! Shared Windows OCR reader (`Windows.Media.Ocr.OcrEngine`) and WinRT MTA guard.
//!
//! Used by both the GUI History text-search indexer and `screenz-cli` / MCP text extraction.
//! Never reads or writes History sidecar files.

use std::{
    sync::Once,
    time::{Duration, Instant},
};

use screenz_core::{
    Bgra8Image,
    ocr::{
        OcrDocument, RawTileWord, Tile, TileConfig, TileMerger, bgra_region_to_gray8,
        bgra_to_gray8_2x, plan_tiles, should_upscale_2x,
    },
};
use windows::{
    Graphics::Imaging::{BitmapBufferAccessMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::{OcrEngine, OcrResult},
    Win32::{
        Foundation::E_FAIL,
        System::{
            Com::CoIncrementMTAUsage,
            WinRT::{IMemoryBufferByteAccess, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        },
    },
    core::Interface,
};

/// Default per-capture OCR work budget (100 MP of tile pixels or 20 seconds active OCR time).
pub const DEFAULT_MAX_PIXELS: u64 = 100_000_000;
pub const DEFAULT_MAX_TIME: Duration = Duration::from_secs(20);

/// Pixel and time budget for a single OCR pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrBudget {
    pub max_pixels: u64,
    pub max_time: Duration,
}

impl Default for OcrBudget {
    fn default() -> Self {
        Self {
            max_pixels: DEFAULT_MAX_PIXELS,
            max_time: DEFAULT_MAX_TIME,
        }
    }
}

/// Availability of Windows OCR on this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum OcrAvailability {
    #[default]
    Unknown = 0,
    Available = 1,
    NoLanguage = 2,
    Unavailable = 3,
}

impl OcrAvailability {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Available,
            2 => Self::NoLanguage,
            3 => Self::Unavailable,
            _ => Self::Unknown,
        }
    }

    pub fn is_unavailable(self) -> bool {
        matches!(self, Self::NoLanguage | Self::Unavailable)
    }

    /// One-line explanation for the Settings > History row when OCR is unavailable.
    pub fn unavailable_reason(self) -> Option<&'static str> {
        match self {
            Self::NoLanguage => Some("Off: no Windows OCR language pack is installed."),
            Self::Unavailable => Some("Off: Windows text recognition could not start."),
            Self::Unknown | Self::Available => None,
        }
    }
}

/// Keeps the process-wide WinRT/COM MTA alive once an MTA consumer has been initialized.
///
/// `windows-rs` caches WinRT activation factories in process-global statics. If the last MTA
/// thread in the process calls `RoUninitialize`, Windows tears down the MTA and those cached
/// factory pointers become dangling on the next worker start. Holding one `CoIncrementMTAUsage`
/// reference prevents MTA teardown while still letting each worker thread cleanly enter and
/// leave the MTA.
pub fn ensure_process_mta() {
    static MTA_KEEPALIVE: Once = Once::new();
    MTA_KEEPALIVE.call_once(|| {
        // SAFETY: `CoIncrementMTAUsage` has no pointer preconditions and holds one process-wide
        // MTA keepalive reference for the remainder of the process lifetime.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// RAII WinRT multi-threaded apartment guard for OCR and UIA worker threads.
pub struct RoMta {
    uninit: bool,
}

impl RoMta {
    pub fn enter() -> Self {
        ensure_process_mta();
        // S_OK (0) or S_FALSE (1) both require a matching RoUninitialize.
        // RPC_E_CHANGED_MODE means this thread already joined another apartment.
        // SAFETY: `RoInitialize` is paired with `RoUninitialize` in `Drop` only when it succeeded.
        let uninit = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
        Self { uninit }
    }
}

impl Drop for RoMta {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: `self.uninit` is true only when `RoInitialize` succeeded on this thread.
            unsafe {
                RoUninitialize();
            }
        }
    }
}

/// Cooperative cancellation / pause decision returned before each OCR tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepControl {
    Continue,
    PauseDrop,
    Stop,
}

/// Result of a single [`WinOcrEngine::recognize_image`] call.
#[derive(Debug)]
pub enum RecognizeOutcome {
    Done(OcrDocument),
    PausedDrop,
    Stopped,
}

/// Stage at which Windows OCR failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcrStage {
    Bitmap,
    Recognize,
    Words,
}

impl OcrStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bitmap => "bitmap",
            Self::Recognize => "recognize",
            Self::Words => "words",
        }
    }
}

/// Structured Windows OCR failure carrying only stage and numeric HRESULT (never window text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrError {
    pub stage: OcrStage,
    pub hr: i32,
}

/// Single-owner wrapper around `Windows.Media.Ocr.OcrEngine` (one call at a time).
pub struct WinOcrEngine {
    engine: OcrEngine,
    max_dim: u32,
}

impl WinOcrEngine {
    /// Probes Windows OCR availability and constructs a dedicated engine for the calling thread.
    pub fn open() -> std::result::Result<Self, OcrAvailability> {
        let avail =
            OcrEngine::AvailableRecognizerLanguages().map_err(|_| OcrAvailability::Unavailable)?;
        let count = avail.Size().map_err(|_| OcrAvailability::Unavailable)?;
        if count == 0 {
            return Err(OcrAvailability::NoLanguage);
        }
        let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
            Ok(e) => e,
            Err(_) => {
                let first = avail.GetAt(0).map_err(|_| OcrAvailability::Unavailable)?;
                OcrEngine::TryCreateFromLanguage(&first)
                    .map_err(|_| OcrAvailability::Unavailable)?
            }
        };
        let max_dim = OcrEngine::MaxImageDimension().map_err(|_| OcrAvailability::Unavailable)?;
        if max_dim < 64 {
            return Err(OcrAvailability::Unavailable);
        }
        Ok(Self { engine, max_dim })
    }

    pub fn max_dimension(&self) -> u32 {
        self.max_dim
    }

    /// Recognizes text and word rectangles in `image` using direct `Gray8` bitmaps,
    /// conditional 2x upscaling for small captures, 2D tiling (`<= 2048 px` with overlap),
    /// seam joining, and a per-capture pixel/time budget.
    pub fn recognize_image(
        &self,
        image: &Bgra8Image,
        budget: OcrBudget,
        mut before_tile: impl FnMut() -> StepControl,
    ) -> std::result::Result<RecognizeOutcome, OcrError> {
        let w = image.width();
        let h = image.height();
        if w == 0 || h == 0 {
            return Ok(RecognizeOutcome::Done(OcrDocument {
                width: w.max(1),
                height: h.max(1),
                partial: false,
                failed: false,
                text: String::new(),
                words: Vec::new(),
            }));
        }

        if should_upscale_2x(w, h, self.max_dim) {
            match before_tile() {
                StepControl::Stop => return Ok(RecognizeOutcome::Stopped),
                StepControl::PauseDrop => return Ok(RecognizeOutcome::PausedDrop),
                StepControl::Continue => {}
            }
            let sb = bgra_to_gray8_bitmap_2x(image).map_err(|e| OcrError {
                stage: OcrStage::Bitmap,
                hr: e.code().0,
            })?;
            let res = self
                .engine
                .RecognizeAsync(&sb)
                .and_then(|op| op.join())
                .map_err(|e| OcrError {
                    stage: OcrStage::Recognize,
                    hr: e.code().0,
                });
            let _ = sb.Close();
            let res = res?;
            let mut words = extract_words(&res).map_err(|e| OcrError {
                stage: OcrStage::Words,
                hr: e.code().0,
            })?;
            for word in &mut words {
                word.x *= 0.5;
                word.y *= 0.5;
                word.w *= 0.5;
                word.h *= 0.5;
            }
            let mut merger = TileMerger::new();
            merger.add_tile_words(
                Tile {
                    x: 0,
                    y: 0,
                    w,
                    h,
                    has_left_seam: false,
                    has_right_seam: false,
                    has_top_seam: false,
                    has_bottom_seam: false,
                },
                words,
            );
            return Ok(RecognizeOutcome::Done(merger.finish(w, h, false)));
        }

        let cfg = TileConfig::for_max_dimension(self.max_dim);
        let tiles = plan_tiles(w, h, cfg);
        let mut merger = TileMerger::new();
        let mut active_time = Duration::ZERO;
        let mut pixels_done = 0u64;
        let mut partial = false;

        for (idx, tile) in tiles.into_iter().enumerate() {
            match before_tile() {
                StepControl::Stop => return Ok(RecognizeOutcome::Stopped),
                StepControl::PauseDrop => return Ok(RecognizeOutcome::PausedDrop),
                StepControl::Continue => {}
            }
            if idx > 0 && (pixels_done >= budget.max_pixels || active_time >= budget.max_time) {
                partial = true;
                break;
            }
            let t0 = Instant::now();
            let sb = bgra_tile_to_gray8_bitmap(image, tile).map_err(|e| OcrError {
                stage: OcrStage::Bitmap,
                hr: e.code().0,
            })?;
            let res = self
                .engine
                .RecognizeAsync(&sb)
                .and_then(|op| op.join())
                .map_err(|e| OcrError {
                    stage: OcrStage::Recognize,
                    hr: e.code().0,
                });
            let _ = sb.Close();
            let res = res?;
            active_time += t0.elapsed();
            pixels_done = pixels_done.saturating_add(u64::from(tile.w) * u64::from(tile.h));
            let words = extract_words(&res).map_err(|e| OcrError {
                stage: OcrStage::Words,
                hr: e.code().0,
            })?;
            merger.add_tile_words(tile, words);
        }

        Ok(RecognizeOutcome::Done(merger.finish(w, h, partial)))
    }
}

fn fill_gray8_bitmap(
    width: u32,
    height: u32,
    fill: impl FnOnce(&mut [u8], usize),
) -> windows::core::Result<SoftwareBitmap> {
    if width == 0 || height == 0 {
        return Err(windows::core::Error::from(E_FAIL));
    }
    let sb = SoftwareBitmap::Create(BitmapPixelFormat::Gray8, width as i32, height as i32)?;
    {
        let buf = sb.LockBuffer(BitmapBufferAccessMode::Write)?;
        let plane = buf.GetPlaneDescription(0)?;
        let mem = buf.CreateReference()?;
        let access: IMemoryBufferByteAccess = mem.cast()?;
        let mut ptr = std::ptr::null_mut();
        let mut cap = 0u32;
        // SAFETY: `access` was queried from `mem` while `buf` holds a write lock on `sb`.
        // We validate `ptr` is non-null, `stride >= width`, and `start + needed_from_start <= cap`
        // before forming the mutable slice, and drop the slice before closing `mem` and `buf`.
        unsafe {
            access.GetBuffer(&mut ptr, &mut cap)?;
            let start = usize::try_from(plane.StartIndex)
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            let stride =
                usize::try_from(plane.Stride).map_err(|_| windows::core::Error::from(E_FAIL))?;
            // Windows SoftwareBitmap(Gray8) pads `stride` to a multiple of 4, while `cap`
            // ends right after the last row's `width` pixels: `start + stride * (height - 1) + width`.
            let needed_from_start = stride
                .checked_mul((height - 1) as usize)
                .and_then(|off| off.checked_add(width as usize))
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let needed = start
                .checked_add(needed_from_start)
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            if ptr.is_null() || stride < width as usize || needed > cap as usize {
                let _ = mem.Close();
                let _ = buf.Close();
                let _ = sb.Close();
                return Err(windows::core::Error::from(E_FAIL));
            }
            let dst = std::slice::from_raw_parts_mut(ptr.add(start), needed_from_start);
            debug_assert_eq!(dst.len(), (height as usize - 1) * stride + width as usize);
            fill(dst, stride);
        }
        mem.Close()?;
        buf.Close()?;
    }
    Ok(sb)
}

fn bgra_tile_to_gray8_bitmap(
    image: &Bgra8Image,
    tile: Tile,
) -> windows::core::Result<SoftwareBitmap> {
    fill_gray8_bitmap(tile.w, tile.h, |dst, dst_stride| {
        bgra_region_to_gray8(
            image.pixels(),
            image.stride() as usize,
            tile.x,
            tile.y,
            tile.w,
            tile.h,
            dst,
            dst_stride,
        );
    })
}

fn bgra_to_gray8_bitmap_2x(image: &Bgra8Image) -> windows::core::Result<SoftwareBitmap> {
    fill_gray8_bitmap(image.width() * 2, image.height() * 2, |dst, dst_stride| {
        bgra_to_gray8_2x(
            image.pixels(),
            image.width(),
            image.height(),
            image.stride() as usize,
            dst,
            dst_stride,
        );
    })
}

fn extract_words(res: &OcrResult) -> windows::core::Result<Vec<RawTileWord>> {
    let mut out = Vec::new();
    for line in res.Lines()? {
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            out.push(RawTileWord {
                text: word.Text()?.to_string_lossy(),
                x: r.X,
                y: r.Y,
                w: r.Width,
                h: r.Height,
            });
        }
    }
    Ok(out)
}
