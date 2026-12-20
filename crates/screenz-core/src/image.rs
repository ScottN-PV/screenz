use core::fmt;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::Rect;

const ALPHA_UNKNOWN: u8 = 0;
const ALPHA_OPAQUE: u8 = 1;
const ALPHA_MEANINGFUL: u8 = 2;

/// Errors raised when constructing or comparing BGRA8 images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    StrideTooSmall { stride: u32, min_stride: u32 },
    BufferTooSmall { actual: usize, required: usize },
    DimensionMismatch { left: (u32, u32), right: (u32, u32) },
    RectOutOfBounds { rect: Rect, width: u32, height: u32 },
    SizeOverflow,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StrideTooSmall { stride, min_stride } => {
                write!(
                    f,
                    "stride {stride} is smaller than minimum row size {min_stride}"
                )
            }
            Self::BufferTooSmall { actual, required } => {
                write!(
                    f,
                    "pixel buffer has {actual} bytes, need at least {required}"
                )
            }
            Self::DimensionMismatch { left, right } => {
                write!(
                    f,
                    "image dimensions differ: {}x{} vs {}x{}",
                    left.0, left.1, right.0, right.1
                )
            }
            Self::RectOutOfBounds {
                rect,
                width,
                height,
            } => {
                write!(
                    f,
                    "rect ({}, {}, {}x{}) is out of bounds for {}x{}",
                    rect.x, rect.y, rect.width, rect.height, width, height
                )
            }
            Self::SizeOverflow => write!(f, "image byte size overflow"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Pixel-by-pixel difference summary between two same-sized BGRA8 images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDiff {
    pub total_pixels: u64,
    pub diff_rgb_pixels: u64,
    pub diff_bgra_pixels: u64,
    pub max_rgb_diff: u8,
    pub max_alpha_diff: u8,
    pub first_rgb_diff: Option<(u32, u32)>,
}

/// Owned 8-bit-per-channel BGRA image stored in top-down row order.
pub struct Bgra8Image {
    width: u32,
    height: u32,
    stride: u32,
    pixels: Vec<u8>,
    alpha_state: AtomicU8,
}

impl fmt::Debug for Bgra8Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bgra8Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("pixels_len", &self.pixels.len())
            .finish()
    }
}

impl Clone for Bgra8Image {
    fn clone(&self) -> Self {
        Self {
            width: self.width,
            height: self.height,
            stride: self.stride,
            pixels: self.pixels.clone(),
            alpha_state: AtomicU8::new(self.alpha_state.load(Ordering::Relaxed)),
        }
    }
}

impl PartialEq for Bgra8Image {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.stride == other.stride
            && self.pixels == other.pixels
    }
}

impl Eq for Bgra8Image {}

impl Bgra8Image {
    pub const BYTES_PER_PIXEL: u32 = 4;

    pub fn new_zeroed(width: u32, height: u32) -> Result<Self, ImageError> {
        let stride = width
            .checked_mul(Self::BYTES_PER_PIXEL)
            .ok_or(ImageError::SizeOverflow)?;
        let len = (stride as usize)
            .checked_mul(height as usize)
            .ok_or(ImageError::SizeOverflow)?;
        Ok(Self {
            width,
            height,
            stride,
            pixels: vec![0; len],
            alpha_state: AtomicU8::new(ALPHA_OPAQUE),
        })
    }

    pub fn from_vec(
        width: u32,
        height: u32,
        stride: u32,
        pixels: Vec<u8>,
    ) -> Result<Self, ImageError> {
        let min_stride = width
            .checked_mul(Self::BYTES_PER_PIXEL)
            .ok_or(ImageError::SizeOverflow)?;
        if stride < min_stride {
            return Err(ImageError::StrideTooSmall { stride, min_stride });
        }
        let required = (stride as usize)
            .checked_mul(height as usize)
            .ok_or(ImageError::SizeOverflow)?;
        if pixels.len() < required {
            return Err(ImageError::BufferTooSmall {
                actual: pixels.len(),
                required,
            });
        }
        Ok(Self {
            width,
            height,
            stride,
            pixels,
            alpha_state: AtomicU8::new(ALPHA_UNKNOWN),
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub const fn stride(&self) -> u32 {
        self.stride
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        self.alpha_state.store(ALPHA_UNKNOWN, Ordering::Relaxed);
        &mut self.pixels
    }

    /// Marks this image as known opaque (no alpha blending required) so callers skip alpha scans.
    pub fn mark_opaque(&self) {
        self.alpha_state.store(ALPHA_OPAQUE, Ordering::Relaxed);
    }

    /// Returns true when the image has both visible alpha (`> 0`) and transparent/translucent
    /// alpha (`< 255`), and no `a == 0` pixels carrying non-zero RGB (opaque GDI/DXGI surfaces).
    /// The result is cached on the image and invalidated whenever `pixels_mut()` is called.
    pub fn has_meaningful_alpha(&self) -> bool {
        match self.alpha_state.load(Ordering::Relaxed) {
            ALPHA_OPAQUE => return false,
            ALPHA_MEANINGFUL => return true,
            _ => {}
        }
        let mut has_nonzero = false;
        let mut has_transparent = false;
        let mut meaningful = true;
        'scan: for y in 0..self.height {
            for px in self.row(y).as_chunks::<4>().0 {
                let a = px[3];
                if a == 0 && (px[0] != 0 || px[1] != 0 || px[2] != 0) {
                    meaningful = false;
                    break 'scan;
                }
                if a > 0 {
                    has_nonzero = true;
                }
                if a < 255 {
                    has_transparent = true;
                }
            }
        }
        let result = meaningful && has_nonzero && has_transparent;
        self.alpha_state.store(
            if result {
                ALPHA_MEANINGFUL
            } else {
                ALPHA_OPAQUE
            },
            Ordering::Relaxed,
        );
        result
    }

    pub fn into_pixels(self) -> Vec<u8> {
        self.pixels
    }

    /// Returns the valid BGRA bytes for row `y` (excluding any trailing stride padding).
    pub fn row(&self, y: u32) -> &[u8] {
        let start = (y as usize) * (self.stride as usize);
        let row_bytes = (self.width as usize) * (Self::BYTES_PER_PIXEL as usize);
        &self.pixels[start..start + row_bytes]
    }

    /// Returns `[b, g, r, a]` for pixel `(x, y)`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let row = self.row(y);
        let offset = (x as usize) * (Self::BYTES_PER_PIXEL as usize);
        [
            row[offset],
            row[offset + 1],
            row[offset + 2],
            row[offset + 3],
        ]
    }

    /// Extracts a tightly packed sub-rectangle from the image.
    pub fn crop(&self, rect: Rect) -> Result<Self, ImageError> {
        if rect.x < 0
            || rect.y < 0
            || (rect.x as u64) + (rect.width as u64) > (self.width as u64)
            || (rect.y as u64) + (rect.height as u64) > (self.height as u64)
        {
            return Err(ImageError::RectOutOfBounds {
                rect,
                width: self.width,
                height: self.height,
            });
        }
        let mut out = Self::new_zeroed(rect.width, rect.height)?;
        self.crop_into(rect, &mut out)?;
        Ok(out)
    }

    /// Copies a sub-rectangle into a pre-allocated destination image of matching dimensions.
    pub fn crop_into(&self, rect: Rect, dst: &mut Self) -> Result<(), ImageError> {
        if rect.x < 0
            || rect.y < 0
            || (rect.x as u64) + (rect.width as u64) > (self.width as u64)
            || (rect.y as u64) + (rect.height as u64) > (self.height as u64)
        {
            return Err(ImageError::RectOutOfBounds {
                rect,
                width: self.width,
                height: self.height,
            });
        }
        if dst.width != rect.width || dst.height != rect.height {
            return Err(ImageError::DimensionMismatch {
                left: (dst.width, dst.height),
                right: (rect.width, rect.height),
            });
        }
        dst.alpha_state.store(ALPHA_UNKNOWN, Ordering::Relaxed);
        let copy_bytes = (rect.width as usize) * (Self::BYTES_PER_PIXEL as usize);
        let src_x_bytes = (rect.x as usize) * (Self::BYTES_PER_PIXEL as usize);
        let dst_stride = dst.stride as usize;
        for dy in 0..rect.height {
            let src_row = self.row(rect.y as u32 + dy);
            let dst_start = (dy as usize) * dst_stride;
            dst.pixels[dst_start..dst_start + copy_bytes]
                .copy_from_slice(&src_row[src_x_bytes..src_x_bytes + copy_bytes]);
        }
        Ok(())
    }

    /// Converts the image to tightly packed RGBA8 bytes into `dst` using `level`.
    pub fn to_rgba_into_with(
        &self,
        dst: &mut [u8],
        level: crate::SimdLevel,
    ) -> Result<(), ImageError> {
        let row_bytes = (self.width as usize)
            .checked_mul(4)
            .ok_or(ImageError::SizeOverflow)?;
        let required = row_bytes
            .checked_mul(self.height as usize)
            .ok_or(ImageError::SizeOverflow)?;
        if dst.len() < required {
            return Err(ImageError::BufferTooSmall {
                actual: dst.len(),
                required,
            });
        }
        if self.stride as usize == row_bytes {
            crate::bgra_to_rgba_with(&self.pixels[..required], &mut dst[..required], level)
        } else {
            for y in 0..self.height {
                let dst_start = (y as usize) * row_bytes;
                crate::bgra_to_rgba_with(
                    self.row(y),
                    &mut dst[dst_start..dst_start + row_bytes],
                    level,
                )?;
            }
            Ok(())
        }
    }

    /// Converts the image to tightly packed 24-bit RGB8 bytes into `dst` using `level`.
    pub fn to_rgb_into_with(
        &self,
        dst: &mut [u8],
        level: crate::SimdLevel,
    ) -> Result<(), ImageError> {
        let dst_row_bytes = (self.width as usize)
            .checked_mul(3)
            .ok_or(ImageError::SizeOverflow)?;
        let required = dst_row_bytes
            .checked_mul(self.height as usize)
            .ok_or(ImageError::SizeOverflow)?;
        if dst.len() < required {
            return Err(ImageError::BufferTooSmall {
                actual: dst.len(),
                required,
            });
        }
        let src_row_bytes = (self.width as usize) * (Self::BYTES_PER_PIXEL as usize);
        if self.stride as usize == src_row_bytes {
            let src_len = src_row_bytes * (self.height as usize);
            crate::bgra_to_rgb_with(&self.pixels[..src_len], &mut dst[..required], level)
        } else {
            for y in 0..self.height {
                let dst_start = (y as usize) * dst_row_bytes;
                crate::bgra_to_rgb_with(
                    self.row(y),
                    &mut dst[dst_start..dst_start + dst_row_bytes],
                    level,
                )?;
            }
            Ok(())
        }
    }

    /// Converts the image into a newly allocated tightly packed RGBA8 buffer.
    pub fn to_rgba(&self) -> Result<Vec<u8>, ImageError> {
        let len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or(ImageError::SizeOverflow)?;
        let mut out = vec![0u8; len];
        self.to_rgba_into_with(&mut out, crate::SimdLevel::best())?;
        Ok(out)
    }

    /// Converts the image into a newly allocated tightly packed 24-bit RGB8 buffer.
    pub fn to_rgb(&self) -> Result<Vec<u8>, ImageError> {
        let len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|p| p.checked_mul(3))
            .ok_or(ImageError::SizeOverflow)?;
        let mut out = vec![0u8; len];
        self.to_rgb_into_with(&mut out, crate::SimdLevel::best())?;
        Ok(out)
    }

    /// Compares two same-sized images pixel by pixel, tracking RGB and alpha separately
    /// because GDI BitBlt typically clears alpha to 0 while D3D11/DXGI leaves it at 255.
    pub fn diff(&self, other: &Self) -> Result<ImageDiff, ImageError> {
        if self.width != other.width || self.height != other.height {
            return Err(ImageError::DimensionMismatch {
                left: (self.width, self.height),
                right: (other.width, other.height),
            });
        }

        let total_pixels = (self.width as u64) * (self.height as u64);
        let mut diff_rgb_pixels = 0u64;
        let mut diff_bgra_pixels = 0u64;
        let mut max_rgb_diff = 0u8;
        let mut max_alpha_diff = 0u8;
        let mut first_rgb_diff = None;

        for y in 0..self.height {
            let left_row = self.row(y);
            let right_row = other.row(y);
            for (x, (lp, rp)) in left_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(right_row.as_chunks::<4>().0.iter())
                .enumerate()
            {
                let db = lp[0].abs_diff(rp[0]);
                let dg = lp[1].abs_diff(rp[1]);
                let dr = lp[2].abs_diff(rp[2]);
                let da = lp[3].abs_diff(rp[3]);
                let rgb_max = db.max(dg).max(dr);
                if rgb_max > 0 {
                    diff_rgb_pixels += 1;
                    if rgb_max > max_rgb_diff {
                        max_rgb_diff = rgb_max;
                    }
                    if first_rgb_diff.is_none() {
                        first_rgb_diff = Some((x as u32, y));
                    }
                }
                if rgb_max > 0 || da > 0 {
                    diff_bgra_pixels += 1;
                }
                if da > max_alpha_diff {
                    max_alpha_diff = da;
                }
            }
        }

        Ok(ImageDiff {
            total_pixels,
            diff_rgb_pixels,
            diff_bgra_pixels,
            max_rgb_diff,
            max_alpha_diff,
            first_rgb_diff,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Bgra8Image, ImageError};
    use crate::Rect;

    #[test]
    fn image_validation_and_stride() {
        assert_eq!(
            Bgra8Image::from_vec(4, 2, 12, vec![0; 24]),
            Err(ImageError::StrideTooSmall {
                stride: 12,
                min_stride: 16
            })
        );
        assert_eq!(
            Bgra8Image::from_vec(4, 2, 16, vec![0; 31]),
            Err(ImageError::BufferTooSmall {
                actual: 31,
                required: 32
            })
        );

        // Stride larger than width * 4 (e.g., 20 bytes for 4 pixels = 4 bytes padding)
        let mut buf = vec![0u8; 40];
        buf[0..4].copy_from_slice(&[10, 20, 30, 255]);
        buf[20..24].copy_from_slice(&[40, 50, 60, 255]);
        let img = Bgra8Image::from_vec(4, 2, 20, buf).unwrap();
        assert_eq!(img.pixel(0, 0), [10, 20, 30, 255]);
        assert_eq!(img.pixel(0, 1), [40, 50, 60, 255]);
        assert_eq!(img.row(0).len(), 16);
    }

    #[test]
    fn image_diff_and_crop() {
        let mut a = Bgra8Image::new_zeroed(2, 2).unwrap();
        let mut b = Bgra8Image::new_zeroed(2, 2).unwrap();
        a.pixels_mut().copy_from_slice(&[
            1, 2, 3, 255, 10, 20, 30, 255, // row 0
            4, 5, 6, 255, 7, 8, 9, 255, // row 1
        ]);
        b.pixels_mut().copy_from_slice(&[
            1, 2, 3, 0, 10, 25, 30, 0, // row 0: pixel (1,0) differs by 5 in G
            4, 5, 6, 0, 7, 8, 9, 0, // row 1
        ]);

        let diff = a.diff(&b).unwrap();
        assert_eq!(diff.total_pixels, 4);
        assert_eq!(diff.diff_rgb_pixels, 1);
        assert_eq!(diff.diff_bgra_pixels, 4);
        assert_eq!(diff.max_rgb_diff, 5);
        assert_eq!(diff.max_alpha_diff, 255);
        assert_eq!(diff.first_rgb_diff, Some((1, 0)));

        let cropped = a.crop(Rect::new(1, 0, 1, 2)).unwrap();
        assert_eq!(cropped.width(), 1);
        assert_eq!(cropped.height(), 2);
        assert_eq!(cropped.pixel(0, 0), [10, 20, 30, 255]);
        assert_eq!(cropped.pixel(0, 1), [7, 8, 9, 255]);

        // Verify stride-aware RGBA and RGB conversion.
        let mut padded = vec![0x99u8; 24]; // 2x2 with stride 12 (4 bytes padding per row)
        padded[0..8].copy_from_slice(&[1, 2, 3, 250, 4, 5, 6, 251]);
        padded[12..20].copy_from_slice(&[7, 8, 9, 252, 10, 11, 12, 253]);
        let img = Bgra8Image::from_vec(2, 2, 12, padded).unwrap();
        assert_eq!(
            img.to_rgba().unwrap(),
            vec![3, 2, 1, 250, 6, 5, 4, 251, 9, 8, 7, 252, 12, 11, 10, 253]
        );
        assert_eq!(
            img.to_rgb().unwrap(),
            vec![3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]
        );
    }

    #[test]
    fn meaningful_alpha_cache_tracks_mutations_and_opaque_hint() {
        let mut img = Bgra8Image::new_zeroed(4, 4).unwrap();
        assert!(!img.has_meaningful_alpha());
        for p in img.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [10, 20, 30, 255];
        }
        assert!(!img.has_meaningful_alpha());
        // Adding a transparent corner invalidates cache via pixels_mut().
        img.pixels_mut()[0..4].copy_from_slice(&[0, 0, 0, 0]);
        assert!(img.has_meaningful_alpha());
        // Cached hit stays true across clones too.
        assert!(img.clone().has_meaningful_alpha());
        // Explicit opaque hint overrides without scanning.
        let mut opaque = Bgra8Image::new_zeroed(2, 2).unwrap();
        opaque.pixels_mut()[0..4].copy_from_slice(&[0, 0, 0, 0]);
        opaque.pixels_mut()[4..8].copy_from_slice(&[10, 20, 30, 255]);
        opaque.mark_opaque();
        assert!(!opaque.has_meaningful_alpha());
    }
}
