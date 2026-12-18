use screenz_core::Bgra8Image;
use screenz_win::RegionPixels;
use std::mem::MaybeUninit;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*},
};
use windows::core::{Error, Result};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const HEADER: usize = 40;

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

pub struct Publication {
    data: OwnedBlock,
    text: Option<OwnedBlock>,
    pub next_try: Instant,
    deadline: Instant,
    delay: Duration,
}

fn alloc_unicode_text(text: &str) -> Result<OwnedBlock> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide
        .len()
        .checked_mul(2)
        .ok_or_else(|| Error::from(E_INVALIDARG))?;
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes)? };
    let owned = OwnedBlock(Some(handle));
    unsafe {
        let ptr = GlobalLock(handle).cast::<u16>();
        if ptr.is_null() {
            return Err(Error::from_thread());
        }
        ptr.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        if let Err(err) = GlobalUnlock(handle)
            && GetLastError() != ERROR_SUCCESS
        {
            return Err(err);
        }
    }
    Ok(owned)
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
            data,
            text: None,
            next_try: now,
            deadline: now + Duration::from_secs(1),
            delay: Duration::from_millis(1),
        })
    }

    /// Attaches UTF-16 text (`CF_UNICODETEXT`) to be published together with the image in a single
    /// clipboard update (`OpenClipboard` -> `EmptyClipboard` -> `CF_DIB` + `CF_UNICODETEXT`).
    pub fn with_text(mut self, text: &str) -> Result<Self> {
        if !text.is_empty() {
            self.text = Some(alloc_unicode_text(text)?);
        }
        Ok(self)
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
        let handle = self.data.0.ok_or_else(|| Error::from(E_INVALIDARG))?;
        let text_handle = self.text.as_ref().and_then(|b| b.0);
        // The capture thread publishes both sources with its resident tab as owner.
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
                SetClipboardData(CF_DIB, Some(HANDLE(handle.0)))?;
                // Ownership of the DIB block transferred to the clipboard.
                self.data.0 = None;
                if let Some(th) = text_handle {
                    SetClipboardData(CF_UNICODETEXT, Some(HANDLE(th.0)))?;
                    if let Some(slot) = self.text.as_mut() {
                        slot.0 = None;
                    }
                }
                Ok(())
            });
            let closed = CloseClipboard();
            result?;
            closed?;
        }
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn test_formats(&self) -> (bool, Option<String>) {
        let has_dib = self.data.0.is_some();
        let text = self.text.as_ref().and_then(|b| b.0).map(|h| unsafe {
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
        let handle = item.data.0.unwrap();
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
        let h = prepared.data.0.unwrap();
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
        let handle = item.data.0.unwrap();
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
        let with_path = Publication::from_image(&image)
            .unwrap()
            .with_text(path)
            .unwrap();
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
}
