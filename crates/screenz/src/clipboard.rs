use screenz_core::Bgra8Image;
use screenz_win::RegionPixels;
use std::fs;
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::{DataExchange::*, Memory::*},
};
use windows::core::{Error, HSTRING, Result};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
pub const CF_HDROP: u32 = 15;
pub const FORMAT_PNG: &str = "PNG";
/// Maximum saved PNG file size loaded into memory for the clipboard `"PNG"` format (32 MiB).
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 32 << 20;
const HEADER: usize = 40;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub trait TextClipboard {
    fn write_text(&mut self, text: &str) -> crate::Result<()>;
}

pub struct WinClipboard {
    pub owner: HWND,
}

impl TextClipboard for WinClipboard {
    fn write_text(&mut self, text: &str) -> crate::Result<()> {
        write_unicode_text(self.owner, text)
    }
}

/// Write UTF-16 text (`CF_UNICODETEXT`) to the Windows clipboard with bounded retry.
pub fn write_unicode_text(owner: HWND, text: &str) -> crate::Result<()> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide.len() * 2;
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes)? };
    let mut owned = OwnedBlock(Some(handle));
    unsafe {
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return Err(Error::from_thread().into());
        }
        ptr.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        let _ = GlobalUnlock(handle);
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut delay = Duration::from_millis(2);
    loop {
        unsafe {
            if OpenClipboard(Some(owner)).is_ok() {
                let res = EmptyClipboard()
                    .and_then(|()| SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0))));
                if res.is_ok() {
                    owned.0 = None;
                }
                let closed = CloseClipboard();
                res?;
                closed?;
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err("clipboard busy".into());
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(25));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareCopyOutcome {
    Copied,
    SkippedNewerContent,
}

pub trait GuardedTextClipboard {
    #[cfg(test)]
    fn sequence_number(&self) -> u32;
    fn write_text_if_unchanged(
        &mut self,
        text: &str,
        expected_seq: u32,
    ) -> crate::Result<ShareCopyOutcome>;
}

pub fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Write UTF-16 text (`CF_UNICODETEXT`) ONLY if the Windows clipboard sequence number
/// still equals `expected_seq`. Never mixes image or file-drop formats.
pub fn write_unicode_text_if_unchanged(
    owner: HWND,
    text: &str,
    expected_seq: u32,
) -> crate::Result<ShareCopyOutcome> {
    if sequence_number() != expected_seq {
        return Ok(ShareCopyOutcome::SkippedNewerContent);
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide.len() * 2;
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes)? };
    let mut owned = OwnedBlock(Some(handle));
    unsafe {
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return Err(Error::from_thread().into());
        }
        ptr.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        let _ = GlobalUnlock(handle);
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut delay = Duration::from_millis(2);
    loop {
        if sequence_number() != expected_seq {
            return Ok(ShareCopyOutcome::SkippedNewerContent);
        }
        unsafe {
            if OpenClipboard(Some(owner)).is_ok() {
                if GetClipboardSequenceNumber() != expected_seq {
                    let _ = CloseClipboard();
                    return Ok(ShareCopyOutcome::SkippedNewerContent);
                }
                let res = EmptyClipboard()
                    .and_then(|()| SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0))));
                if res.is_ok() {
                    owned.0 = None;
                }
                let closed = CloseClipboard();
                res?;
                closed?;
                return Ok(ShareCopyOutcome::Copied);
            }
        }
        if Instant::now() >= deadline {
            return Err("clipboard busy".into());
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(25));
    }
}

impl GuardedTextClipboard for WinClipboard {
    #[cfg(test)]
    fn sequence_number(&self) -> u32 {
        sequence_number()
    }
    fn write_text_if_unchanged(
        &mut self,
        text: &str,
        expected_seq: u32,
    ) -> crate::Result<ShareCopyOutcome> {
        write_unicode_text_if_unchanged(self.owner, text, expected_seq)
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct FakeGuardedClipboard {
    pub seq: u32,
    pub writes: Vec<String>,
}

#[cfg(test)]
impl GuardedTextClipboard for FakeGuardedClipboard {
    fn sequence_number(&self) -> u32 {
        self.seq
    }
    fn write_text_if_unchanged(
        &mut self,
        text: &str,
        expected_seq: u32,
    ) -> crate::Result<ShareCopyOutcome> {
        if self.seq != expected_seq {
            return Ok(ShareCopyOutcome::SkippedNewerContent);
        }
        self.writes.push(text.to_owned());
        self.seq = self.seq.wrapping_add(1);
        Ok(ShareCopyOutcome::Copied)
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct FakeClipboard {
    pub writes: Vec<String>,
}

#[cfg(test)]
impl TextClipboard for FakeClipboard {
    fn write_text(&mut self, text: &str) -> crate::Result<()> {
        self.writes.push(text.to_owned());
        Ok(())
    }
}

fn header(width: u32, height: u32) -> [u8; HEADER] {
    let mut bytes = [0; HEADER];
    bytes[0..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
    bytes[4..8].copy_from_slice(&width.to_le_bytes());
    bytes[8..12].copy_from_slice(&height.to_le_bytes());
    bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&(width * height * 4).to_le_bytes());
    bytes
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn opaque_avx2(dst: &mut [MaybeUninit<[u8; 4]>], src: &[u8]) {
    use std::arch::x86_64::*;
    let alpha = _mm256_set1_epi32(0xff000000u32 as i32);
    let (blocks, tail) = dst.as_chunks_mut::<8>();
    let (source, remainder) = src.as_chunks::<32>();
    for (out, input) in blocks.iter_mut().zip(source) {
        // Both chunks span exactly 32 bytes. Neither the staging pitch nor the DIB header requires AVX alignment.
        unsafe {
            let v = _mm256_loadu_si256(input.as_ptr().cast());
            _mm256_storeu_si256(out.as_mut_ptr().cast(), _mm256_or_si256(v, alpha));
        }
    }
    opaque_portable(tail, remainder);
}

fn opaque_portable(dst: &mut [MaybeUninit<[u8; 4]>], src: &[u8]) {
    for (pixel, &[b, g, r, _]) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
        pixel.write([b, g, r, 255]);
    }
}

fn write_row(dst: &mut [MaybeUninit<[u8; 4]>], src: &[u8]) {
    assert_eq!(dst.len() * 4, src.len());
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        // The CPU supports AVX2 and the slices have matching pixel counts.
        return unsafe { opaque_avx2(dst, src) };
    }
    opaque_portable(dst, src);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardFormat {
    Standard(u32),
    Registered(&'static str),
}

impl ClipboardFormat {
    fn resolve(self) -> Result<u32> {
        match self {
            Self::Standard(id) => Ok(id),
            Self::Registered(name) => {
                let wide = HSTRING::from(name);
                let id = unsafe { RegisterClipboardFormatW(&wide) };
                if id == 0 {
                    return Err(Error::from_thread());
                }
                Ok(id)
            }
        }
    }
}

struct Entry {
    format: ClipboardFormat,
    block: OwnedBlock,
}

pub struct Publication {
    entries: Vec<Entry>,
    pub next_try: Instant,
    deadline: Instant,
    delay: Duration,
}

fn alloc_bytes(bytes: &[u8]) -> Result<OwnedBlock> {
    if bytes.is_empty() {
        return Err(Error::from(E_INVALIDARG));
    }
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len())? };
    let owned = OwnedBlock(Some(handle));
    unsafe {
        let ptr = GlobalLock(handle).cast::<u8>();
        if ptr.is_null() {
            return Err(Error::from_thread());
        }
        ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        let size = GlobalSize(handle);
        if size > bytes.len() {
            ptr.add(bytes.len()).write_bytes(0, size - bytes.len());
        }
        if let Err(err) = GlobalUnlock(handle)
            && GetLastError() != ERROR_SUCCESS
        {
            return Err(err);
        }
    }
    Ok(owned)
}

fn alloc_unicode_text(text: &str) -> Result<OwnedBlock> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide
        .len()
        .checked_mul(2)
        .ok_or_else(|| Error::from(E_INVALIDARG))?;
    let mut bytes = Vec::with_capacity(byte_len);
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    alloc_bytes(&bytes)
}

/// Validates and returns raw PNG bytes for the registered `"PNG"` clipboard format.
pub fn png_clipboard_bytes(png: &[u8]) -> Result<Vec<u8>> {
    if png.len() < PNG_SIGNATURE.len() || &png[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(Error::from(E_INVALIDARG));
    }
    Ok(png.to_vec())
}

/// Builds raw `CF_HDROP` (`DROPFILES`, `pFiles=20`, `fWide=1`) bytes for a single Windows path
/// followed by a double UTF-16 NUL terminator.
pub fn dropfiles_bytes(path: &Path) -> Result<Vec<u8>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(Error::from(E_INVALIDARG));
    }
    let byte_len = 20usize
        .checked_add(
            wide.len()
                .checked_mul(2)
                .ok_or_else(|| Error::from(E_INVALIDARG))?,
        )
        .and_then(|n| n.checked_add(4))
        .ok_or_else(|| Error::from(E_INVALIDARG))?;
    let mut out = Vec::with_capacity(byte_len);
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    for unit in wide {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]); // double UTF-16 NUL
    Ok(out)
}

fn read_png_capped(path: &Path, max_bytes: usize) -> std::result::Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("metadata: {e}"))?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!("png size {} exceeds cap {max_bytes}", meta.len()));
    }
    let file = fs::File::open(path).map_err(|e| format!("open: {e}"))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read: {e}"))?;
    if buf.len() > max_bytes {
        return Err(format!("png size {} exceeds cap {max_bytes}", buf.len()));
    }
    png_clipboard_bytes(&buf).map_err(|_| "invalid png signature".to_owned())
}

fn resolve_entries(
    entries: &mut Vec<Entry>,
    mut resolver: impl FnMut(ClipboardFormat) -> Result<u32>,
) -> Result<Vec<u32>> {
    let mut ids = Vec::with_capacity(entries.len());
    let mut i = 0;
    while i < entries.len() {
        let format = entries[i].format;
        match resolver(format) {
            Ok(id) => {
                ids.push(id);
                i += 1;
            }
            Err(err) if format == ClipboardFormat::Registered(FORMAT_PNG) => {
                crate::log::recovered(format!("clipboard png format register failed: {err}"));
                entries.remove(i);
            }
            Err(err) => return Err(err),
        }
    }
    if entries.is_empty() {
        return Err(Error::from(E_INVALIDARG));
    }
    Ok(ids)
}

fn publish_entries<E>(
    entries: &mut [Entry],
    format_ids: &[u32],
    mut set_data: impl FnMut(u32, HGLOBAL) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    for (&id, entry) in format_ids.iter().zip(entries.iter_mut()) {
        if let Some(handle) = entry.block.0 {
            set_data(id, handle)?;
            // Ownership transferred to the clipboard; Drop must not GlobalFree this block.
            entry.block.0 = None;
        }
    }
    Ok(())
}

struct OwnedBlock(Option<HGLOBAL>);
// The block has one owner. Only unlocked, process-wide global memory crosses threads.
unsafe impl Send for OwnedBlock {}
impl Publication {
    pub fn prepare(pixels: &RegionPixels<'_>) -> Result<Self> {
        let (width, height) = pixels.size();
        Self::from_rows(width, height, |y| pixels.row(y))
    }

    pub fn from_image(image: &Bgra8Image) -> Result<Self> {
        Self::from_rows(image.width(), image.height(), |y| image.row(y))
    }
    pub fn from_scroll(rows: &screenz_stitch::Rows) -> Result<Self> {
        Self::from_rows(rows.width(), rows.height() as u32, |y| rows.row(y))
    }
    fn from_rows<'a>(width: u32, height: u32, row: impl Fn(u32) -> &'a [u8]) -> Result<Self> {
        Self::fill_rows(width, height, |y, dst| write_row(dst, row(y)))
    }
    pub fn from_render(render: &crate::library::editor::render::Render<'_>) -> Result<Self> {
        let r = render.region;
        let mut buf = vec![0; r.w as usize * 4];
        Self::fill_rows(r.w as u32, r.h as u32, |y, dst| {
            render.row(y, &mut buf);
            write_row(dst, &buf);
        })
    }
    fn fill_rows(
        width: u32,
        height: u32,
        mut fill: impl FnMut(u32, &mut [MaybeUninit<[u8; 4]>]),
    ) -> Result<Self> {
        let bytes = width
            .checked_mul(height)
            .and_then(|v| v.checked_mul(4))
            .filter(|n| *n > 0)
            .ok_or_else(|| Error::from(E_INVALIDARG))? as usize;
        let len = HEADER
            .checked_add(bytes)
            .ok_or_else(|| Error::from(E_INVALIDARG))?;
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, len)? };
        let data = OwnedBlock(Some(handle));
        unsafe {
            let ptr = GlobalLock(handle).cast::<u8>();
            if ptr.is_null() {
                return Err(Error::from_thread());
            }
            // The allocation is uninitialized. Initialize each pixel once before publication.
            ptr.copy_from_nonoverlapping(header(width, height).as_ptr(), HEADER);
            let dst = std::slice::from_raw_parts_mut(
                ptr.add(HEADER).cast::<MaybeUninit<[u8; 4]>>(),
                bytes / 4,
            );
            for (target, y) in dst.chunks_exact_mut(width as usize).zip((0..height).rev()) {
                fill(y, target);
            }
            // GlobalAlloc may round the requested size up. Do not expose heap padding.
            let size = GlobalSize(handle);
            if size > len {
                ptr.add(len).write_bytes(0, size - len);
            }
            if let Err(err) = GlobalUnlock(handle)
                && GetLastError() != ERROR_SUCCESS
            {
                return Err(err);
            }
        }
        let now = Instant::now();
        Ok(Self {
            entries: vec![Entry {
                format: ClipboardFormat::Standard(CF_DIB),
                block: data,
            }],
            next_try: now,
            deadline: now + Duration::from_secs(1),
            delay: Duration::from_millis(1),
        })
    }

    fn push_format(&mut self, format: ClipboardFormat, bytes: &[u8]) -> Result<()> {
        self.entries.push(Entry {
            format,
            block: alloc_bytes(bytes)?,
        });
        Ok(())
    }

    fn prepend_format(&mut self, format: ClipboardFormat, bytes: &[u8]) -> Result<()> {
        self.entries.insert(
            0,
            Entry {
                format,
                block: alloc_bytes(bytes)?,
            },
        );
        Ok(())
    }

    fn push_text(&mut self, text: &str) -> Result<()> {
        if !text.is_empty() {
            self.entries.push(Entry {
                format: ClipboardFormat::Standard(CF_UNICODETEXT),
                block: alloc_unicode_text(text)?,
            });
        }
        Ok(())
    }

    /// Attaches formats for a saved History PNG file in the exact write sequence:
    /// `"PNG"`, `CF_DIB`, `CF_HDROP`, `CF_UNICODETEXT`.
    ///
    /// Image-capable targets (such as PowerPoint and Outlook) prefer the image formats, while
    /// text-only targets (such as Notepad) paste the saved file path. If the PNG cannot be read
    /// or exceeds [`MAX_CLIPBOARD_PNG_BYTES`], `"PNG"` is omitted without failing `CF_DIB` or text.
    /// Non-regular or missing paths leave the `CF_DIB` publication unchanged.
    pub fn with_saved_path(self, path: &Path) -> Self {
        self.with_saved_path_capped(path, MAX_CLIPBOARD_PNG_BYTES)
    }

    fn with_saved_path_capped(mut self, path: &Path, max_png_bytes: usize) -> Self {
        let is_regular = fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        });
        if !is_regular {
            return self;
        }
        match read_png_capped(path, max_png_bytes) {
            Ok(png) => {
                if let Err(err) = self.prepend_format(ClipboardFormat::Registered(FORMAT_PNG), &png)
                {
                    crate::log::recovered(format!("clipboard png alloc: {err}"));
                }
            }
            Err(reason) => crate::log::recovered(format!("clipboard png skipped: {reason}")),
        }
        match dropfiles_bytes(path) {
            Ok(bytes) => {
                if let Err(err) = self.push_format(ClipboardFormat::Standard(CF_HDROP), &bytes) {
                    crate::log::recovered(format!("clipboard hdrop alloc: {err}"));
                }
            }
            Err(err) => crate::log::recovered(format!("clipboard hdrop skipped: {err}")),
        }
        let path_text = path.to_string_lossy();
        if let Err(err) = self.push_text(&path_text) {
            crate::log::recovered(format!("clipboard text skipped: {err}"));
        }
        self
    }

    /// Restarts the 1-second clipboard retry budget (for example after waiting for a History file).
    pub fn reset_retry(&mut self) {
        let now = Instant::now();
        self.next_try = now;
        self.deadline = now + Duration::from_secs(1);
        self.delay = Duration::from_millis(1);
    }

    pub fn try_publish(&mut self, owner: HWND) -> Result<bool> {
        let now = Instant::now();
        if now < self.next_try {
            return Ok(false);
        }
        if self.entries.is_empty() || self.entries.iter().any(|e| e.block.0.is_none()) {
            return Err(Error::from(E_INVALIDARG));
        }
        // Resolve format IDs before opening or emptying the clipboard. If optional "PNG"
        // registration fails, omit "PNG" gracefully rather than failing CF_DIB.
        let ids = resolve_entries(&mut self.entries, ClipboardFormat::resolve)?;
        // The capture thread publishes all formats in sequence with its resident tab as owner.
        unsafe {
            if let Err(err) = OpenClipboard(Some(owner)) {
                if now >= self.deadline {
                    return Err(err);
                }
                self.next_try = (now + self.delay).min(self.deadline);
                self.delay = (self.delay * 2).min(Duration::from_millis(50));
                return Ok(false);
            }
            let result = EmptyClipboard().and_then(|()| {
                publish_entries(&mut self.entries, &ids, |id, handle| {
                    SetClipboardData(id, Some(HANDLE(handle.0))).map(|_| ())
                })
            });
            let closed = CloseClipboard();
            result?;
            closed?;
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn test_formats(&self) -> (bool, Option<String>) {
        let has_dib = self
            .entries
            .iter()
            .any(|e| e.format == ClipboardFormat::Standard(CF_DIB) && e.block.0.is_some());
        let text = self
            .entries
            .iter()
            .find(|e| e.format == ClipboardFormat::Standard(CF_UNICODETEXT))
            .and_then(|e| e.block.0)
            .map(|h| unsafe {
                let ptr = GlobalLock(h).cast::<u16>();
                assert!(!ptr.is_null());
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(h);
                s
            });
        (has_dib, text)
    }

    #[cfg(test)]
    pub(crate) fn test_format_sequence(&self) -> Vec<ClipboardFormat> {
        self.entries.iter().map(|e| e.format).collect()
    }
}
impl Drop for OwnedBlock {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = unsafe { GlobalFree(Some(h)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prepared(image: &Bgra8Image) -> Publication {
        Publication::from_rows(image.width(), image.height(), |y| image.row(y)).unwrap()
    }

    fn write_dib(image: &Bgra8Image, buffer: &mut [u8]) {
        let item = prepared(image);
        let handle = item.entries[0].block.0.unwrap();
        unsafe {
            assert!(buffer.len() <= GlobalSize(handle));
            let ptr = GlobalLock(handle).cast::<u8>();
            assert!(!ptr.is_null());
            buffer.copy_from_slice(std::slice::from_raw_parts(ptr, buffer.len()));
            let _ = GlobalUnlock(handle);
        }
    }
    #[test]
    fn edited_dib_is_only_the_redacted_crop_with_zero_padding() {
        use crate::library::editor::{Doc, Mark, Style, Tool, render::Render};
        let style = Style { color: 1, width: 1 };
        let mut src = Bgra8Image::new_zeroed(91, 89).unwrap();
        for (i, p) in src
            .pixels_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            *p = [(i % 199) as u8, 17, 34, 255];
        }
        let doc = Doc(vec![
            Mark::new(Tool::Crop, (13, 12), (69, 76), style),
            Mark::new(Tool::Blur, (19, 20), (48, 62), style),
        ]);
        let render = Render::new(&src, &doc).unwrap();
        let view = render.scaled(57, 65).unwrap();
        let prepared = Publication::from_render(&render).unwrap();
        let h = prepared.entries[0].block.0.unwrap();
        unsafe {
            let ptr = GlobalLock(h);
            assert!(!ptr.is_null());
            let data = std::slice::from_raw_parts(ptr.cast::<u8>(), GlobalSize(h));
            assert!(data[..HEADER] == header(57, 65));
            for y in 0..65 {
                let at = HEADER + (64 - y) * 57 * 4;
                assert!(&data[at..at + 57 * 4] == view.row(y as u32));
            }
            assert!(data[HEADER + 57 * 65 * 4..].iter().all(|v| *v == 0));
            let _ = GlobalUnlock(h);
        }
    }

    #[test]
    fn dib_allocation_is_unlocked_without_opening_the_clipboard() {
        let item = prepared(&Bgra8Image::new_zeroed(800, 600).unwrap());
        let handle = item.entries[0].block.0.unwrap();
        assert_eq!(unsafe { GlobalFlags(handle) } & 0xff, 0);
        assert!(unsafe { GlobalSize(handle) } >= HEADER + 800 * 600 * 4);
    }

    #[test]
    fn dib_is_opaque_even_with_zero_or_partial_source_alpha() {
        let image =
            Bgra8Image::from_vec(3, 1, 12, vec![1, 2, 3, 0, 4, 5, 6, 127, 7, 8, 9, 255]).unwrap();
        let mut dib = [0; HEADER + 12];
        write_dib(&image, &mut dib);
        assert_eq!(&dib[HEADER..], &[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]);
    }

    #[test]
    fn opaque_copy_covers_unaligned_rows_and_vector_tails() {
        for width in 1..=37 {
            let src: Vec<_> = (0..width * 4 + 1).map(|i| (i * 19) as u8).collect();
            let mut out = vec![MaybeUninit::uninit(); width];
            write_row(&mut out, &src[1..]);
            for (p, input) in out.iter().zip(src[1..].as_chunks::<4>().0) {
                // write_row initializes all four channels for every output pixel.
                let pixel = unsafe { p.assume_init() };
                assert!(pixel[..3] == input[..3] && pixel[3] == 255);
            }
        }
    }
    #[test]
    fn bottom_up_dib_is_tightly_packed() {
        let image = Bgra8Image::from_vec(1, 2, 8, (1..=16).collect()).unwrap();
        let mut dib = [255; 48];
        write_dib(&image, &mut dib);
        assert_eq!(
            &dib[0..16],
            &[40, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 32, 0]
        );
        assert_eq!(&dib[16..24], &[0, 0, 0, 0, 8, 0, 0, 0]);
        assert_eq!(&dib[24..40], &[0; 16]);
        assert_eq!(&dib[40..], &[9, 10, 11, 255, 1, 2, 3, 255]);
    }

    #[test]
    fn publication_with_text_prepares_both_dib_and_unicode_path_without_opening_clipboard() {
        let image = Bgra8Image::new_zeroed(4, 4).unwrap();
        let plain = Publication::from_image(&image).unwrap();
        assert_eq!(plain.test_formats(), (true, None));

        let path =
            r"C:\Users\example\AppData\Local\Screenz\history\screenz-000000000000000001-4x4.png";
        let mut with_path = Publication::from_image(&image).unwrap();
        with_path.push_text(path).unwrap();
        assert_eq!(with_path.test_formats(), (true, Some(path.to_owned())));
    }

    #[test]
    fn reset_retry_restarts_one_second_deadline_after_delay() {
        let img = Bgra8Image::new_zeroed(4, 4).unwrap();
        let mut item = Publication::from_image(&img).unwrap();
        let expired = Instant::now() - Duration::from_secs(5);
        item.deadline = expired;
        item.next_try = expired;
        item.delay = Duration::from_millis(50);

        item.reset_retry();

        let now = Instant::now();
        assert!(item.deadline > now + Duration::from_millis(800));
        assert!(item.next_try <= now + Duration::from_millis(5));
        assert_eq!(item.delay, Duration::from_millis(1));
    }

    fn sample_png() -> Vec<u8> {
        // Minimal valid PNG byte sequence (header + IHDR chunk) for pure unit tests.
        let mut out = PNG_SIGNATURE.to_vec();
        out.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1]);
        out
    }

    fn read_entry_bytes(pub_item: &Publication, index: usize, len: usize) -> Vec<u8> {
        let handle = pub_item.entries[index].block.0.unwrap();
        unsafe {
            assert!(len <= GlobalSize(handle));
            let ptr = GlobalLock(handle).cast::<u8>();
            assert!(!ptr.is_null());
            let slice = std::slice::from_raw_parts(ptr, len).to_vec();
            let _ = GlobalUnlock(handle);
            slice
        }
    }

    #[test]
    fn png_clipboard_bytes_accepts_valid_png_and_rejects_invalid() {
        let png = sample_png();
        assert_eq!(png_clipboard_bytes(&png).unwrap(), png);
        assert!(png_clipboard_bytes(&[]).is_err());
        assert!(png_clipboard_bytes(b"not a png").is_err());
    }

    #[test]
    fn dropfiles_bytes_matches_win32_wide_dropfiles_layout() {
        let p = Path::new(r"C:\Users\Jöhn #1\shot.png");
        let buf = dropfiles_bytes(p).unwrap();
        let expected_wide: Vec<u16> = p.as_os_str().encode_wide().collect();
        assert_eq!(buf.len(), 20 + expected_wide.len() * 2 + 4);
        assert_eq!(u32::from_le_bytes(buf[0..4].try_into().unwrap()), 20);
        assert_eq!(&buf[4..16], &[0u8; 12]);
        assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 1);
        let units: Vec<u16> = buf[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        assert_eq!(&units[..expected_wide.len()], expected_wide.as_slice());
        assert_eq!(&units[expected_wide.len()..], &[0u16, 0u16]);
        assert!(dropfiles_bytes(Path::new("")).is_err());
    }

    #[test]
    fn publication_with_saved_path_uses_exact_format_order_and_default_stays_dib_only() {
        let img = Bgra8Image::new_zeroed(4, 4).unwrap();
        let plain = Publication::from_image(&img).unwrap();
        assert_eq!(
            plain.test_format_sequence(),
            vec![ClipboardFormat::Standard(CF_DIB)]
        );

        let dir = std::env::temp_dir().join(format!("screenz-clip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let png_path = dir.join("screenz-000000000000000001-4x4.png");
        let png = sample_png();
        fs::write(&png_path, &png).unwrap();

        let pub_item = Publication::from_image(&img)
            .unwrap()
            .with_saved_path(&png_path);
        assert_eq!(
            pub_item.test_format_sequence(),
            vec![
                ClipboardFormat::Registered(FORMAT_PNG),
                ClipboardFormat::Standard(CF_DIB),
                ClipboardFormat::Standard(CF_HDROP),
                ClipboardFormat::Standard(CF_UNICODETEXT),
            ]
        );
        assert_eq!(read_entry_bytes(&pub_item, 0, png.len()), png);
        let expected_drop = dropfiles_bytes(&png_path).unwrap();
        assert_eq!(
            read_entry_bytes(&pub_item, 2, expected_drop.len()),
            expected_drop
        );
        assert_eq!(
            pub_item.test_formats(),
            (true, Some(png_path.to_string_lossy().into_owned()))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn publication_with_saved_path_degrades_safely_on_oversized_invalid_or_missing_file() {
        let img = Bgra8Image::new_zeroed(4, 4).unwrap();
        let dir =
            std::env::temp_dir().join(format!("screenz-clip-fallback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Oversized PNG omits "PNG" while preserving CF_DIB, CF_HDROP, CF_UNICODETEXT.
        let big_path = dir.join("big.png");
        fs::write(&big_path, sample_png()).unwrap();
        let capped = Publication::from_image(&img)
            .unwrap()
            .with_saved_path_capped(&big_path, 4);
        assert_eq!(
            capped.test_format_sequence(),
            vec![
                ClipboardFormat::Standard(CF_DIB),
                ClipboardFormat::Standard(CF_HDROP),
                ClipboardFormat::Standard(CF_UNICODETEXT),
            ]
        );

        // Non-PNG bytes omit "PNG" while preserving CF_DIB, CF_HDROP, CF_UNICODETEXT.
        let bad_path = dir.join("not-png.png");
        fs::write(&bad_path, b"not a png file").unwrap();
        let bad = Publication::from_image(&img)
            .unwrap()
            .with_saved_path(&bad_path);
        assert_eq!(
            bad.test_format_sequence(),
            vec![
                ClipboardFormat::Standard(CF_DIB),
                ClipboardFormat::Standard(CF_HDROP),
                ClipboardFormat::Standard(CF_UNICODETEXT),
            ]
        );

        // Missing file or directory keeps CF_DIB unchanged without error.
        let missing = Publication::from_image(&img)
            .unwrap()
            .with_saved_path(&dir.join("missing.png"));
        assert_eq!(
            missing.test_format_sequence(),
            vec![ClipboardFormat::Standard(CF_DIB)]
        );
        let dir_only = Publication::from_image(&img).unwrap().with_saved_path(&dir);
        assert_eq!(
            dir_only.test_format_sequence(),
            vec![ClipboardFormat::Standard(CF_DIB)]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_entries_transfers_ownership_only_for_accepted_blocks_and_frees_rest_on_error() {
        let img = Bgra8Image::new_zeroed(4, 4).unwrap();
        let path = Path::new(r"C:\Temp\shot.png");
        let png = sample_png();
        let hdrop = dropfiles_bytes(path).unwrap();

        for fail_at in [Some(0usize), Some(1), Some(2), Some(3), None] {
            let mut pub_item = Publication::from_image(&img).unwrap();
            pub_item
                .prepend_format(ClipboardFormat::Registered(FORMAT_PNG), &png)
                .unwrap();
            pub_item
                .push_format(ClipboardFormat::Standard(CF_HDROP), &hdrop)
                .unwrap();
            pub_item.push_text(path.to_str().unwrap()).unwrap();
            let ids = [0xC100u32, CF_DIB, CF_HDROP, CF_UNICODETEXT];
            let mut accepted_ids = Vec::new();
            let mut accepted_blocks: Vec<OwnedBlock> = Vec::new();
            let mut idx = 0usize;

            let res = publish_entries(&mut pub_item.entries, &ids, |id, handle| {
                let cur = idx;
                idx += 1;
                if fail_at == Some(cur) {
                    return Err("simulated SetClipboardData failure");
                }
                accepted_ids.push(id);
                // Re-wrap in OwnedBlock so our test frees fake-accepted HGLOBALs on drop.
                accepted_blocks.push(OwnedBlock(Some(handle)));
                Ok(())
            });

            match fail_at {
                None => {
                    assert!(res.is_ok());
                    assert_eq!(accepted_ids, ids);
                    assert!(pub_item.entries.iter().all(|e| e.block.0.is_none()));
                }
                Some(k) => {
                    assert!(res.is_err());
                    assert_eq!(accepted_ids, &ids[..k]);
                    for (i, entry) in pub_item.entries.iter().enumerate() {
                        if i < k {
                            assert!(entry.block.0.is_none(), "entry {i} already accepted");
                        } else {
                            assert!(
                                entry.block.0.is_some(),
                                "entry {i} must remain owned to free"
                            );
                        }
                    }
                }
            }
            // Drop both pub_item (frees unaccepted blocks) and accepted_blocks (frees simulated clipboard blocks).
            drop(pub_item);
            drop(accepted_blocks);
        }
    }

    #[test]
    fn resolve_entries_omits_png_when_registration_fails_and_keeps_dib_and_path() {
        let img = Bgra8Image::new_zeroed(4, 4).unwrap();
        let path = Path::new(r"C:\Temp\shot.png");
        let png = sample_png();
        let hdrop = dropfiles_bytes(path).unwrap();

        let mut pub_item = Publication::from_image(&img).unwrap();
        pub_item
            .prepend_format(ClipboardFormat::Registered(FORMAT_PNG), &png)
            .unwrap();
        pub_item
            .push_format(ClipboardFormat::Standard(CF_HDROP), &hdrop)
            .unwrap();
        pub_item.push_text(path.to_str().unwrap()).unwrap();

        let ids = resolve_entries(&mut pub_item.entries, |fmt| match fmt {
            ClipboardFormat::Registered(FORMAT_PNG) => Err(Error::from(E_FAIL)),
            ClipboardFormat::Standard(id) => Ok(id),
            ClipboardFormat::Registered(_) => Ok(0xC200),
        })
        .unwrap();

        assert_eq!(ids, vec![CF_DIB, CF_HDROP, CF_UNICODETEXT]);
        assert_eq!(
            pub_item.test_format_sequence(),
            vec![
                ClipboardFormat::Standard(CF_DIB),
                ClipboardFormat::Standard(CF_HDROP),
                ClipboardFormat::Standard(CF_UNICODETEXT),
            ]
        );
        assert_eq!(
            pub_item.test_formats(),
            (true, Some(path.to_string_lossy().into_owned()))
        );
    }
}
