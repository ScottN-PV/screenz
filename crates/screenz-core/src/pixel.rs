//! Pixel format conversions (BGRA8 to RGBA8 and RGB8) with runtime x86 SIMD dispatch.

use crate::ImageError;

/// SIMD implementation tier for pixel format conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdLevel {
    Scalar,
    Ssse3,
    Avx2,
}

impl SimdLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Ssse3 => "ssse3",
            Self::Avx2 => "avx2",
        }
    }

    /// Returns the fastest SIMD tier supported by the current CPU at runtime.
    pub fn best() -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                return Self::Avx2;
            }
            if std::arch::is_x86_feature_detected!("ssse3") {
                return Self::Ssse3;
            }
        }
        Self::Scalar
    }

    /// Reports whether the current CPU supports this SIMD tier at runtime.
    pub fn is_supported(self) -> bool {
        match self {
            Self::Scalar => true,
            Self::Ssse3 => {
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                {
                    std::arch::is_x86_feature_detected!("ssse3")
                }
                #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                {
                    false
                }
            }
            Self::Avx2 => {
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                {
                    std::arch::is_x86_feature_detected!("avx2")
                }
                #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                {
                    false
                }
            }
        }
    }
}

/// Converts tightly packed BGRA8 pixels to RGBA8 using the fastest runtime-detected SIMD tier.
pub fn bgra_to_rgba(src: &[u8], dst: &mut [u8]) -> Result<(), ImageError> {
    bgra_to_rgba_with(src, dst, SimdLevel::best())
}

/// Converts tightly packed BGRA8 pixels to RGBA8 using `level` (falling back to the highest
/// supported lower tier if the CPU lacks `level`).
pub fn bgra_to_rgba_with(src: &[u8], dst: &mut [u8], level: SimdLevel) -> Result<(), ImageError> {
    let pixel_count = validate_bgra_src(src)?;
    let required = pixel_count.checked_mul(4).ok_or(ImageError::SizeOverflow)?;
    if dst.len() < required {
        return Err(ImageError::BufferTooSmall {
            actual: dst.len(),
            required,
        });
    }
    let dst = &mut dst[..required];

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    match level {
        SimdLevel::Avx2 if std::arch::is_x86_feature_detected!("avx2") => {
            // SAFETY: Runtime check above confirmed AVX2 support; slices have matching 4*N lengths.
            unsafe { bgra_to_rgba_avx2(src, dst) };
            return Ok(());
        }
        SimdLevel::Avx2 | SimdLevel::Ssse3 if std::arch::is_x86_feature_detected!("ssse3") => {
            // SAFETY: Runtime check above confirmed SSSE3 support; slices have matching 4*N lengths.
            unsafe { bgra_to_rgba_ssse3(src, dst) };
            return Ok(());
        }
        _ => {}
    }

    let _ = level;
    bgra_to_rgba_scalar(src, dst);
    Ok(())
}

/// Converts tightly packed BGRA8 pixels to 24-bit RGB8 (dropping alpha) using the fastest
/// runtime-detected SIMD tier.
pub fn bgra_to_rgb(src: &[u8], dst: &mut [u8]) -> Result<(), ImageError> {
    bgra_to_rgb_with(src, dst, SimdLevel::best())
}

/// Converts tightly packed BGRA8 pixels to 24-bit RGB8 (dropping alpha) using `level`
/// (falling back to the highest supported lower tier if the CPU lacks `level`).
pub fn bgra_to_rgb_with(src: &[u8], dst: &mut [u8], level: SimdLevel) -> Result<(), ImageError> {
    let pixel_count = validate_bgra_src(src)?;
    let required = pixel_count.checked_mul(3).ok_or(ImageError::SizeOverflow)?;
    if dst.len() < required {
        return Err(ImageError::BufferTooSmall {
            actual: dst.len(),
            required,
        });
    }
    let dst = &mut dst[..required];

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    match level {
        SimdLevel::Avx2 if std::arch::is_x86_feature_detected!("avx2") => {
            // SAFETY: Runtime check above confirmed AVX2 support; `src.len() == 4*N` and `dst.len() == 3*N`.
            unsafe { bgra_to_rgb_avx2(src, dst) };
            return Ok(());
        }
        SimdLevel::Avx2 | SimdLevel::Ssse3 if std::arch::is_x86_feature_detected!("ssse3") => {
            // SAFETY: Runtime check above confirmed SSSE3 support; `src.len() == 4*N` and `dst.len() == 3*N`.
            unsafe { bgra_to_rgb_ssse3(src, dst) };
            return Ok(());
        }
        _ => {}
    }

    let _ = level;
    bgra_to_rgb_scalar(src, dst);
    Ok(())
}

fn validate_bgra_src(src: &[u8]) -> Result<usize, ImageError> {
    if !src.len().is_multiple_of(4) {
        return Err(ImageError::BufferTooSmall {
            actual: src.len(),
            required: src.len() + (4 - (src.len() % 4)),
        });
    }
    Ok(src.len() / 4)
}

#[inline]
fn bgra_to_rgba_scalar(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

#[inline]
fn bgra_to_rgb_scalar(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<3>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "ssse3")]
unsafe fn bgra_to_rgba_ssse3(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    debug_assert_eq!(src.len(), dst.len());
    debug_assert!(src.len().is_multiple_of(4));

    let mask = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let mut offset = 0usize;
    let len = src.len();
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();

    // Unrolled 64-byte (16-pixel) loop hides load-to-use latency on out-of-order cores.
    while offset + 64 <= len {
        // SAFETY: `offset + 64 <= len` guarantees 64 readable bytes in `src` and writable bytes in `dst`.
        unsafe {
            let v0 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(offset).cast()), mask);
            let v1 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(offset + 16).cast()), mask);
            let v2 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(offset + 32).cast()), mask);
            let v3 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(offset + 48).cast()), mask);
            _mm_storeu_si128(dp.add(offset).cast(), v0);
            _mm_storeu_si128(dp.add(offset + 16).cast(), v1);
            _mm_storeu_si128(dp.add(offset + 32).cast(), v2);
            _mm_storeu_si128(dp.add(offset + 48).cast(), v3);
        }
        offset += 64;
    }

    while offset + 16 <= len {
        // SAFETY: `offset + 16 <= len` guarantees 16 valid bytes in `src` and `dst`.
        unsafe {
            let v = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(offset).cast()), mask);
            _mm_storeu_si128(dp.add(offset).cast(), v);
        }
        offset += 16;
    }

    if offset < len {
        bgra_to_rgba_scalar(&src[offset..], &mut dst[offset..]);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn bgra_to_rgba_avx2(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    debug_assert_eq!(src.len(), dst.len());
    debug_assert!(src.len().is_multiple_of(4));

    let mask = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, //
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
    );
    let mut offset = 0usize;
    let len = src.len();
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();

    while offset + 128 <= len {
        // SAFETY: `offset + 128 <= len` guarantees 128 valid bytes in `src` and `dst`.
        unsafe {
            let v0 = _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(offset).cast()), mask);
            let v1 = _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(offset + 32).cast()), mask);
            let v2 = _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(offset + 64).cast()), mask);
            let v3 = _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(offset + 96).cast()), mask);
            _mm256_storeu_si256(dp.add(offset).cast(), v0);
            _mm256_storeu_si256(dp.add(offset + 32).cast(), v1);
            _mm256_storeu_si256(dp.add(offset + 64).cast(), v2);
            _mm256_storeu_si256(dp.add(offset + 96).cast(), v3);
        }
        offset += 128;
    }

    while offset + 32 <= len {
        // SAFETY: `offset + 32 <= len` guarantees 32 valid bytes in `src` and `dst`.
        unsafe {
            let v = _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(offset).cast()), mask);
            _mm256_storeu_si256(dp.add(offset).cast(), v);
        }
        offset += 32;
    }

    if offset < len {
        bgra_to_rgba_scalar(&src[offset..], &mut dst[offset..]);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "ssse3")]
unsafe fn bgra_to_rgb_ssse3(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let pixels = src.len() / 4;
    debug_assert_eq!(src.len(), pixels * 4);
    debug_assert_eq!(dst.len(), pixels * 3);

    // Packs 4 BGRA pixels into 12 RGB bytes in lanes 0..12, zeroing lanes 12..16.
    let mask = _mm_setr_epi8(2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1);
    let mut sp = src.as_ptr();
    let mut dp = dst.as_mut_ptr();
    let mut i = 0usize;

    // Pack 16 pixels (64 src bytes) into 3 non-overlapping 16-byte stores (48 dst bytes).
    while i + 16 <= pixels {
        // SAFETY: `i + 16 <= pixels` guarantees 64 readable src bytes and 48 writable dst bytes.
        unsafe {
            let p0 = _mm_shuffle_epi8(_mm_loadu_si128(sp.cast()), mask);
            let p1 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(16).cast()), mask);
            let p2 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(32).cast()), mask);
            let p3 = _mm_shuffle_epi8(_mm_loadu_si128(sp.add(48).cast()), mask);

            let out0 = _mm_or_si128(p0, _mm_slli_si128::<12>(p1));
            let out1 = _mm_or_si128(_mm_srli_si128::<4>(p1), _mm_slli_si128::<8>(p2));
            let out2 = _mm_or_si128(_mm_srli_si128::<8>(p2), _mm_slli_si128::<4>(p3));

            _mm_storeu_si128(dp.cast(), out0);
            _mm_storeu_si128(dp.add(16).cast(), out1);
            _mm_storeu_si128(dp.add(32).cast(), out2);

            sp = sp.add(64);
            dp = dp.add(48);
        }
        i += 16;
    }

    if i < pixels {
        bgra_to_rgb_scalar(&src[i * 4..], &mut dst[i * 3..]);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn bgra_to_rgb_avx2(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::*;

    let pixels = src.len() / 4;
    debug_assert_eq!(src.len(), pixels * 4);
    debug_assert_eq!(dst.len(), pixels * 3);

    let shuf = _mm256_setr_epi8(
        2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1, //
        2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1,
    );
    // Compacts the two 12-byte (3-dword) RGB blocks into contiguous bytes 0..24.
    let perm = _mm256_setr_epi32(0, 1, 2, 4, 5, 6, 3, 7);

    let mut sp = src.as_ptr();
    let mut dp = dst.as_mut_ptr();
    let mut i = 0usize;

    // 16 pixels (64 src bytes -> 48 dst bytes) per iteration using non-overlapping 16B+8B stores.
    while i + 16 <= pixels {
        // SAFETY: `i + 16 <= pixels` guarantees 64 readable src bytes and 48 writable dst bytes.
        unsafe {
            let v0 = _mm256_permutevar8x32_epi32(
                _mm256_shuffle_epi8(_mm256_loadu_si256(sp.cast()), shuf),
                perm,
            );
            let v1 = _mm256_permutevar8x32_epi32(
                _mm256_shuffle_epi8(_mm256_loadu_si256(sp.add(32).cast()), shuf),
                perm,
            );

            _mm_storeu_si128(dp.cast(), _mm256_castsi256_si128(v0));
            _mm_storel_epi64(dp.add(16).cast(), _mm256_extracti128_si256::<1>(v0));
            _mm_storeu_si128(dp.add(24).cast(), _mm256_castsi256_si128(v1));
            _mm_storel_epi64(dp.add(40).cast(), _mm256_extracti128_si256::<1>(v1));

            sp = sp.add(64);
            dp = dp.add(48);
        }
        i += 16;
    }

    while i + 8 <= pixels {
        // SAFETY: `i + 8 <= pixels` guarantees 32 readable src bytes and 24 writable dst bytes.
        unsafe {
            let v = _mm256_permutevar8x32_epi32(
                _mm256_shuffle_epi8(_mm256_loadu_si256(sp.cast()), shuf),
                perm,
            );
            _mm_storeu_si128(dp.cast(), _mm256_castsi256_si128(v));
            _mm_storel_epi64(dp.add(16).cast(), _mm256_extracti128_si256::<1>(v));
            sp = sp.add(32);
            dp = dp.add(24);
        }
        i += 8;
    }

    if i < pixels {
        bgra_to_rgb_scalar(&src[i * 4..], &mut dst[i * 3..]);
    }
}

#[cfg(test)]
mod tests {
    use super::{SimdLevel, bgra_to_rgb, bgra_to_rgb_with, bgra_to_rgba, bgra_to_rgba_with};
    use crate::ImageError;

    fn pattern_bgra(pixel_count: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(pixel_count * 4);
        for i in 0..pixel_count {
            let b = ((i * 37 + 11) & 0xFF) as u8;
            let g = ((i * 73 + 29) & 0xFF) as u8;
            let r = ((i * 131 + 53) & 0xFF) as u8;
            let a = ((i * 19 + 200) & 0xFF) as u8;
            buf.extend_from_slice(&[b, g, r, a]);
        }
        buf
    }

    fn expected_rgba(bgra: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bgra.len());
        for px in bgra.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        out
    }

    fn expected_rgb(bgra: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity((bgra.len() / 4) * 3);
        for px in bgra.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        out
    }

    #[test]
    fn bgra_to_rgba_matches_across_all_tiers_and_lengths() {
        let lengths = [
            0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 257,
        ];
        for n in lengths {
            let src = pattern_bgra(n);
            let want = expected_rgba(&src);

            for level in [SimdLevel::Scalar, SimdLevel::Ssse3, SimdLevel::Avx2] {
                let mut dst = vec![0xAA; want.len()];
                bgra_to_rgba_with(&src, &mut dst, level).unwrap();
                assert_eq!(dst, want, "RGBA mismatch for n={n}, level={level:?}");
            }

            let mut auto = vec![0x55; want.len()];
            bgra_to_rgba(&src, &mut auto).unwrap();
            assert_eq!(auto, want, "RGBA auto mismatch for n={n}");
        }
    }

    #[test]
    fn bgra_to_rgb_matches_across_all_tiers_and_lengths() {
        let lengths = [
            0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 257,
        ];
        for n in lengths {
            let src = pattern_bgra(n);
            let want = expected_rgb(&src);

            for level in [SimdLevel::Scalar, SimdLevel::Ssse3, SimdLevel::Avx2] {
                // Include trailing sentinel bytes to verify SIMD stores never write out of bounds.
                let mut dst = vec![0xEE; want.len() + 32];
                bgra_to_rgb_with(&src, &mut dst[..want.len()], level).unwrap();
                assert_eq!(
                    &dst[..want.len()],
                    want.as_slice(),
                    "RGB mismatch for n={n}, level={level:?}"
                );
                assert!(
                    dst[want.len()..].iter().all(|&b| b == 0xEE),
                    "RGB overwrote sentinel bytes for n={n}, level={level:?}"
                );
            }

            let mut auto = vec![0x55; want.len()];
            bgra_to_rgb(&src, &mut auto).unwrap();
            assert_eq!(auto, want, "RGB auto mismatch for n={n}");
        }
    }

    #[test]
    fn unaligned_slices_convert_cleanly() {
        let base = pattern_bgra(67);
        let mut padded_src = vec![0xFF; 1];
        padded_src.extend_from_slice(&base);
        let src = &padded_src[1..];
        let want_rgba = expected_rgba(src);
        let want_rgb = expected_rgb(src);

        for level in [SimdLevel::Scalar, SimdLevel::Ssse3, SimdLevel::Avx2] {
            let mut padded_rgba = vec![0x11; want_rgba.len() + 3];
            bgra_to_rgba_with(src, &mut padded_rgba[3..], level).unwrap();
            assert_eq!(&padded_rgba[3..], want_rgba.as_slice());

            let mut padded_rgb = vec![0x22; want_rgb.len() + 5];
            bgra_to_rgb_with(src, &mut padded_rgb[5..], level).unwrap();
            assert_eq!(&padded_rgb[5..], want_rgb.as_slice());
        }
    }

    #[test]
    fn validates_buffer_lengths() {
        let mut dst = vec![0u8; 8];
        assert!(matches!(
            bgra_to_rgba(&[0, 1, 2], &mut dst),
            Err(ImageError::BufferTooSmall { .. })
        ));
        assert!(matches!(
            bgra_to_rgba(&[0; 12], &mut dst),
            Err(ImageError::BufferTooSmall {
                actual: 8,
                required: 12
            })
        ));
        assert!(matches!(
            bgra_to_rgb(&[0; 12], &mut dst),
            Err(ImageError::BufferTooSmall {
                actual: 8,
                required: 9
            })
        ));
    }

    #[test]
    fn simd_conversions_preserve_leading_and_trailing_sentinel_bytes() {
        const LEAD: usize = 33;
        const TRAIL: usize = 64;
        const SENTINEL_LEAD: u8 = 0xC3;
        const SENTINEL_TRAIL: u8 = 0xA5;

        let lengths = [
            0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 48, 49, 63, 64, 65, 127, 128,
            129, 255, 256, 257,
        ];

        for n in lengths {
            let src = pattern_bgra(n);
            let want_rgba = expected_rgba(&src);
            let want_rgb = expected_rgb(&src);

            for level in [SimdLevel::Scalar, SimdLevel::Ssse3, SimdLevel::Avx2] {
                // Exact-length slice flanked by leading and trailing sentinel bytes.
                let mut rgba_exact = vec![SENTINEL_TRAIL; LEAD + want_rgba.len() + TRAIL];
                rgba_exact[..LEAD].fill(SENTINEL_LEAD);
                bgra_to_rgba_with(&src, &mut rgba_exact[LEAD..LEAD + want_rgba.len()], level)
                    .unwrap();
                assert!(rgba_exact[..LEAD].iter().all(|&b| b == SENTINEL_LEAD));
                assert_eq!(
                    &rgba_exact[LEAD..LEAD + want_rgba.len()],
                    want_rgba.as_slice()
                );
                assert!(
                    rgba_exact[LEAD + want_rgba.len()..]
                        .iter()
                        .all(|&b| b == SENTINEL_TRAIL),
                    "bgra_to_rgba overwrote trailing sentinel for n={n}, level={level:?}"
                );

                // Oversized destination slice: trailing bytes beyond `4 * n` must remain untouched.
                let mut rgba_over = vec![SENTINEL_TRAIL; want_rgba.len() + TRAIL];
                bgra_to_rgba_with(&src, &mut rgba_over, level).unwrap();
                assert_eq!(&rgba_over[..want_rgba.len()], want_rgba.as_slice());
                assert!(
                    rgba_over[want_rgba.len()..]
                        .iter()
                        .all(|&b| b == SENTINEL_TRAIL),
                    "bgra_to_rgba overwrote oversized tail for n={n}, level={level:?}"
                );

                // Exact-length RGB slice flanked by leading and trailing sentinel bytes.
                let mut rgb_exact = vec![SENTINEL_TRAIL; LEAD + want_rgb.len() + TRAIL];
                rgb_exact[..LEAD].fill(SENTINEL_LEAD);
                bgra_to_rgb_with(&src, &mut rgb_exact[LEAD..LEAD + want_rgb.len()], level).unwrap();
                assert!(rgb_exact[..LEAD].iter().all(|&b| b == SENTINEL_LEAD));
                assert_eq!(&rgb_exact[LEAD..LEAD + want_rgb.len()], want_rgb.as_slice());
                assert!(
                    rgb_exact[LEAD + want_rgb.len()..]
                        .iter()
                        .all(|&b| b == SENTINEL_TRAIL),
                    "bgra_to_rgb overwrote trailing sentinel for n={n}, level={level:?}"
                );

                // Oversized destination slice: trailing bytes beyond `3 * n` must remain untouched.
                let mut rgb_over = vec![SENTINEL_TRAIL; want_rgb.len() + TRAIL];
                bgra_to_rgb_with(&src, &mut rgb_over, level).unwrap();
                assert_eq!(&rgb_over[..want_rgb.len()], want_rgb.as_slice());
                assert!(
                    rgb_over[want_rgb.len()..]
                        .iter()
                        .all(|&b| b == SENTINEL_TRAIL),
                    "bgra_to_rgb overwrote oversized tail for n={n}, level={level:?}"
                );
            }
        }
    }
}
