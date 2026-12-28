// Straight BGRA for PNG and ICO. The HICON bitmap needs premultiplied channels.
// Geometry: Screenz H4 ("The Scroll Z") — rounded navy tile with rim,
// cyan top region bar, white scroll diagonal, and green bottom scrolling bar
// (bevelled at its right end from 32 px up).

const TILE_FILL: [u8; 3] = [0x38, 0x22, 0x0f]; // #0f2238
const TILE_RIM_LARGE: [u8; 3] = [0xa1, 0x6d, 0x3e]; // #3e6da1 (n >= 40)
const TILE_RIM_SMALL: [u8; 3] = [0xb5, 0x7b, 0x48]; // #487bb5 (n <= 32)
const GLYPH_INK: [u8; 3] = [0xff, 0xf7, 0xf2]; // #f2f7ff
const ACCENT_CYAN: [u8; 3] = [0xde, 0xbc, 0x5c]; // #5cbcde
const ACCENT_GREEN: [u8; 3] = [0x19, 0xac, 0x78]; // #78ac19

const SUBSAMPLES: i32 = 16;
const SUBSAMPLE_COUNT: u32 = (SUBSAMPLES * SUBSAMPLES) as u32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Spec {
    m: i32,
    rim: i32,
    r: f64,
    gx0: i32,
    gx1: i32,
    t: i32,
    wd: f64,
    bevel: i32,
    rim_bgr: [u8; 3],
}

fn solve_wd(w_glyph: f64, h_diag: f64, t: f64) -> f64 {
    let target_sq = (0.96 * t) * (0.96 * t);
    let h_sq = h_diag * h_diag;
    let mut lo = 0.0f64;
    let mut hi = w_glyph;
    for _ in 0..52 {
        let mid = 0.5 * (lo + hi);
        let dx = w_glyph - mid;
        let lhs = (mid * mid) * h_sq;
        let rhs = target_sq * (h_sq + dx * dx);
        if lhs < rhs {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    ((0.5 * (lo + hi)) * 2.0).round_ties_even() * 0.5
}

fn spec(n: i32) -> Spec {
    match n {
        16 => Spec {
            m: 0,
            rim: 1,
            r: 3.5,
            gx0: 3,
            gx1: 13,
            t: 2,
            wd: 3.0,
            bevel: 0,
            rim_bgr: TILE_RIM_SMALL,
        },
        20 => Spec {
            m: 0,
            rim: 1,
            r: 4.5,
            gx0: 3,
            gx1: 17,
            t: 3,
            wd: 4.5,
            bevel: 0,
            rim_bgr: TILE_RIM_SMALL,
        },
        24 => Spec {
            m: 0,
            rim: 1,
            r: 5.5,
            gx0: 4,
            gx1: 20,
            t: 3,
            wd: 4.5,
            bevel: 0,
            rim_bgr: TILE_RIM_SMALL,
        },
        32 => Spec {
            m: 1,
            rim: 1,
            r: 6.5,
            gx0: 7,
            gx1: 25,
            t: 4,
            wd: 6.0,
            bevel: 2,
            rim_bgr: TILE_RIM_SMALL,
        },
        40 => Spec {
            m: 2,
            rim: 1,
            r: 8.0,
            gx0: 9,
            gx1: 31,
            t: 5,
            wd: 7.5,
            bevel: 2,
            rim_bgr: TILE_RIM_LARGE,
        },
        48 => Spec {
            m: 2,
            rim: 1,
            r: 10.0,
            gx0: 10,
            gx1: 38,
            t: 6,
            wd: 9.0,
            bevel: 3,
            rim_bgr: TILE_RIM_LARGE,
        },
        64 => Spec {
            m: 3,
            rim: 2,
            r: 14.0,
            gx0: 14,
            gx1: 50,
            t: 8,
            wd: 12.0,
            bevel: 4,
            rim_bgr: TILE_RIM_LARGE,
        },
        96 => Spec {
            m: 4,
            rim: 2,
            r: 20.0,
            gx0: 21,
            gx1: 75,
            t: 12,
            wd: 18.0,
            bevel: 5,
            rim_bgr: TILE_RIM_LARGE,
        },
        128 => Spec {
            m: 6,
            rim: 3,
            r: 27.0,
            gx0: 28,
            gx1: 100,
            t: 16,
            wd: 24.0,
            bevel: 7,
            rim_bgr: TILE_RIM_LARGE,
        },
        256 => Spec {
            m: 12,
            rim: 6,
            r: 54.0,
            gx0: 56,
            gx1: 200,
            t: 32,
            wd: 48.0,
            bevel: 14,
            rim_bgr: TILE_RIM_LARGE,
        },
        _ => {
            // Intermediate sizes not in the standard icon table use the integer-grid
            // formula (n >= 40 formulas directly; n < 40 keeps the 1 px lifted rim,
            // half-integer outer corner radius, and bevel starting at n >= 32).
            let nf = f64::from(n);
            let (m, rim, r, rim_bgr) = if n >= 40 {
                (
                    (0.046875 * nf).round_ties_even() as i32,
                    ((0.0234375 * nf).round_ties_even() as i32).max(1),
                    (0.2109375 * nf).round_ties_even(),
                    TILE_RIM_LARGE,
                )
            } else {
                (
                    i32::from(n >= 28),
                    1,
                    (0.2109375 * nf).round_ties_even().max(2.0) + 0.5,
                    TILE_RIM_SMALL,
                )
            };
            let gx0 = ((0.21875 * nf).round_ties_even() as i32).max(m + rim + 1);
            let gx1 = (n - gx0).max(gx0 + 2);
            let max_t = ((gx1 - gx0 - 1) / 2).max(1);
            let t = ((0.125 * nf).round_ties_even() as i32).max(2).min(max_t);
            let bevel = if n >= 32 {
                (0.45 * f64::from(t)).round_ties_even() as i32
            } else {
                0
            };
            let h_diag = f64::from((gx1 - gx0 - 2 * t).max(1));
            let wd = solve_wd(f64::from(gx1 - gx0), h_diag, f64::from(t));
            Spec {
                m,
                rim,
                r,
                gx0,
                gx1,
                t,
                wd,
                bevel,
                rim_bgr,
            }
        }
    }
}

#[inline]
fn bgra(bgr: [u8; 3], a: u8) -> u32 {
    u32::from_le_bytes([bgr[0], bgr[1], bgr[2], a])
}

#[inline]
fn in_rounded_rect(px: f64, py: f64, x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> bool {
    if px < x0 || px > x1 || py < y0 || py > y1 {
        return false;
    }
    if r <= 0.0 {
        return true;
    }
    let dx = if px < x0 + r {
        (x0 + r) - px
    } else if px > x1 - r {
        px - (x1 - r)
    } else {
        0.0
    };
    let dy = if py < y0 + r {
        (y0 + r) - py
    } else if py > y1 - r {
        py - (y1 - r)
    } else {
        0.0
    };
    dx * dx + dy * dy <= r * r
}

#[inline]
fn in_diagonal(px: f64, py: f64, s: &Spec) -> bool {
    let y_top = f64::from(s.gx0 + s.t);
    let y_bot = f64::from(s.gx1 - s.t);
    if py < y_top || py > y_bot {
        return false;
    }
    let h = y_bot - y_top;
    let gx0 = f64::from(s.gx0);
    let gx1 = f64::from(s.gx1);
    let span = (gx1 - s.wd) - gx0;
    let dy = py - y_top;
    (px - (gx1 - s.wd)) * h + span * dy >= 0.0 && (px - gx1) * h + span * dy <= 0.0
}

#[inline]
fn in_bottom_bar(px: f64, py: f64, s: &Spec) -> bool {
    let y_top = f64::from(s.gx1 - s.t);
    let y_bot = f64::from(s.gx1);
    let gx0 = f64::from(s.gx0);
    let gx1 = f64::from(s.gx1);
    if py < y_top || py > y_bot || px < gx0 || px > gx1 {
        return false;
    }
    if s.bevel <= 0 {
        return true;
    }
    let half_t = 0.5 * f64::from(s.t);
    let y_mid = y_bot - half_t;
    (px - gx1) * half_t + f64::from(s.bevel) * (py - y_mid).abs() <= 0.0
}

pub fn pixel(n: i32, x: i32, y: i32) -> u32 {
    if n <= 0 || x < 0 || x >= n || y < 0 || y >= n {
        return 0;
    }
    let s = spec(n);
    let o0 = s.m;
    let o1 = n - s.m;
    if x < o0 || x >= o1 || y < o0 || y >= o1 {
        return 0;
    }
    let gx0 = s.gx0;
    let gx1 = s.gx1;
    let gy0 = s.gx0;
    let gy1 = s.gx1;
    let t = s.t;

    // Straight integer-aligned bar interiors: exact full pixels.
    if x >= gx0 && x < gx1 && y >= gy0 && y < gy0 + t {
        return bgra(ACCENT_CYAN, 255);
    }
    if x >= gx0 && x < gx1 - s.bevel && y >= gy1 - t && y < gy1 {
        return bgra(ACCENT_GREEN, 255);
    }

    let o0f = f64::from(o0);
    let o1f = f64::from(o1);
    let i0 = o0 + s.rim;
    let i1 = o1 - s.rim;
    let xf = f64::from(x);
    let yf = f64::from(y);
    let clear_of_corners =
        (xf >= o0f + s.r && xf + 1.0 <= o1f - s.r) || (yf >= o0f + s.r && yf + 1.0 <= o1f - s.r);

    if clear_of_corners {
        if x < i0 || x >= i1 || y < i0 || y >= i1 {
            return bgra(s.rim_bgr, 255);
        }
        let in_diag_band = y >= gy0 + t && y < gy1 - t && x >= gx0 && x < gx1;
        let in_bevel_box = s.bevel > 0 && x >= gx1 - s.bevel && x < gx1 && y >= gy1 - t && y < gy1;
        if !in_diag_band && !in_bevel_box {
            return bgra(TILE_FILL, 255);
        }
    }

    let i0f = f64::from(i0);
    let i1f = f64::from(i1);
    let r_in = (s.r - f64::from(s.rim)).max(0.0);
    let inv_sub = 1.0 / f64::from(SUBSAMPLES);

    let mut sum_b = 0u32;
    let mut sum_g = 0u32;
    let mut sum_r = 0u32;
    let mut sum_a = 0u32;

    for sy in 0..SUBSAMPLES {
        let py = yf + (f64::from(sy) + 0.5) * inv_sub;
        for sx in 0..SUBSAMPLES {
            let px = xf + (f64::from(sx) + 0.5) * inv_sub;
            if !in_rounded_rect(px, py, o0f, o0f, o1f, o1f, s.r) {
                continue;
            }
            let bgr = if !in_rounded_rect(px, py, i0f, i0f, i1f, i1f, r_in) {
                s.rim_bgr
            } else if in_diagonal(px, py, &s) {
                GLYPH_INK
            } else if in_bottom_bar(px, py, &s) {
                ACCENT_GREEN
            } else {
                TILE_FILL
            };
            sum_b += u32::from(bgr[0]);
            sum_g += u32::from(bgr[1]);
            sum_r += u32::from(bgr[2]);
            sum_a += 1;
        }
    }

    if sum_a == 0 {
        return 0;
    }
    let half = sum_a / 2;
    let b = ((sum_b + half) / sum_a) as u8;
    let g = ((sum_g + half) / sum_a) as u8;
    let r = ((sum_r + half) / sum_a) as u8;
    let a = ((sum_a * 255 + SUBSAMPLE_COUNT / 2) / SUBSAMPLE_COUNT) as u8;
    u32::from_le_bytes([b, g, r, a])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct TableRow {
        n: i32,
        m: i32,
        rim: i32,
        r: f64,
        gx0: i32,
        gx1: i32,
        t: i32,
        wd: f64,
        bevel: i32,
        rim_u32: u32,
    }

    const TILE_FILL_U32: u32 = 0xff0f_2238;
    const RIM_LARGE_U32: u32 = 0xff3e_6da1;
    const RIM_SMALL_U32: u32 = 0xff48_7bb5;
    const INK_U32: u32 = 0xfff2_f7ff;
    const CYAN_U32: u32 = 0xff5c_bcde;
    const GREEN_U32: u32 = 0xff78_ac19;

    // Precomputed geometry table from the H4 specification.
    // `r` is the outer corner radius in the exact unit of the table (including .5 for n <= 32).
    const GEOMETRY_TABLE: [TableRow; 10] = [
        TableRow {
            n: 16,
            m: 0,
            rim: 1,
            r: 3.5,
            gx0: 3,
            gx1: 13,
            t: 2,
            wd: 3.0,
            bevel: 0,
            rim_u32: RIM_SMALL_U32,
        },
        TableRow {
            n: 20,
            m: 0,
            rim: 1,
            r: 4.5,
            gx0: 3,
            gx1: 17,
            t: 3,
            wd: 4.5,
            bevel: 0,
            rim_u32: RIM_SMALL_U32,
        },
        TableRow {
            n: 24,
            m: 0,
            rim: 1,
            r: 5.5,
            gx0: 4,
            gx1: 20,
            t: 3,
            wd: 4.5,
            bevel: 0,
            rim_u32: RIM_SMALL_U32,
        },
        TableRow {
            n: 32,
            m: 1,
            rim: 1,
            r: 6.5,
            gx0: 7,
            gx1: 25,
            t: 4,
            wd: 6.0,
            bevel: 2,
            rim_u32: RIM_SMALL_U32,
        },
        TableRow {
            n: 40,
            m: 2,
            rim: 1,
            r: 8.0,
            gx0: 9,
            gx1: 31,
            t: 5,
            wd: 7.5,
            bevel: 2,
            rim_u32: RIM_LARGE_U32,
        },
        TableRow {
            n: 48,
            m: 2,
            rim: 1,
            r: 10.0,
            gx0: 10,
            gx1: 38,
            t: 6,
            wd: 9.0,
            bevel: 3,
            rim_u32: RIM_LARGE_U32,
        },
        TableRow {
            n: 64,
            m: 3,
            rim: 2,
            r: 14.0,
            gx0: 14,
            gx1: 50,
            t: 8,
            wd: 12.0,
            bevel: 4,
            rim_u32: RIM_LARGE_U32,
        },
        TableRow {
            n: 96,
            m: 4,
            rim: 2,
            r: 20.0,
            gx0: 21,
            gx1: 75,
            t: 12,
            wd: 18.0,
            bevel: 5,
            rim_u32: RIM_LARGE_U32,
        },
        TableRow {
            n: 128,
            m: 6,
            rim: 3,
            r: 27.0,
            gx0: 28,
            gx1: 100,
            t: 16,
            wd: 24.0,
            bevel: 7,
            rim_u32: RIM_LARGE_U32,
        },
        TableRow {
            n: 256,
            m: 12,
            rim: 6,
            r: 54.0,
            gx0: 56,
            gx1: 200,
            t: 32,
            wd: 48.0,
            bevel: 14,
            rim_u32: RIM_LARGE_U32,
        },
    ];

    #[test]
    fn spec_matches_literal_geometry_table() {
        for row in GEOMETRY_TABLE {
            let s = spec(row.n);
            // spec(n).r stores the outer corner radius directly in the table unit.
            assert_eq!(s.m, row.m, "m for n={}", row.n);
            assert_eq!(s.rim, row.rim, "rim for n={}", row.n);
            assert_eq!(s.r, row.r, "r for n={}", row.n);
            assert_eq!(s.gx0, row.gx0, "gx0 for n={}", row.n);
            assert_eq!(s.gx1, row.gx1, "gx1 for n={}", row.n);
            assert_eq!(s.t, row.t, "t for n={}", row.n);
            assert_eq!(s.wd, row.wd, "wd for n={}", row.n);
            assert_eq!(s.bevel, row.bevel, "bevel for n={}", row.n);
            assert_eq!(
                bgra(s.rim_bgr, 255),
                row.rim_u32,
                "rim color for n={}",
                row.n
            );
        }
    }

    #[test]
    fn table_sizes_match_geometry_spec() {
        for row in GEOMETRY_TABLE {
            let n = row.n;
            let expected_rim = row.rim_u32;

            // Corners outside the rounded tile are completely transparent.
            assert_eq!(pixel(n, 0, 0), 0, "top-left outside for n={n}");
            assert_eq!(pixel(n, n - 1, 0), 0, "top-right outside for n={n}");
            assert_eq!(pixel(n, 0, n - 1), 0, "bottom-left outside for n={n}");
            assert_eq!(pixel(n, n - 1, n - 1), 0, "bottom-right outside for n={n}");

            // Margin outside [m, n - m) has alpha 0 on all four sides.
            for m_idx in 0..row.m {
                assert_eq!(pixel(n, n / 2, m_idx), 0, "top margin n={n}");
                assert_eq!(pixel(n, n / 2, n - 1 - m_idx), 0, "bottom margin n={n}");
                assert_eq!(pixel(n, m_idx, n / 2), 0, "left margin n={n}");
                assert_eq!(pixel(n, n - 1 - m_idx, n / 2), 0, "right margin n={n}");
            }

            // Straight rim strips at midpoints are exact full pixels.
            for r_idx in 0..row.rim {
                assert_eq!(
                    pixel(n, n / 2, row.m + r_idx),
                    expected_rim,
                    "top rim n={n}"
                );
                assert_eq!(
                    pixel(n, n / 2, n - 1 - row.m - r_idx),
                    expected_rim,
                    "bottom rim n={n}"
                );
                assert_eq!(
                    pixel(n, row.m + r_idx, n / 2),
                    expected_rim,
                    "left rim n={n}"
                );
                assert_eq!(
                    pixel(n, n - 1 - row.m - r_idx, n / 2),
                    expected_rim,
                    "right rim n={n}"
                );
            }

            // Navy tile interior between rim and bars is exact.
            assert_eq!(
                pixel(n, n / 2, row.m + row.rim),
                TILE_FILL_U32,
                "top tile fill n={n}"
            );
            assert_eq!(
                pixel(n, n / 2, n - 1 - row.m - row.rim),
                TILE_FILL_U32,
                "bottom tile fill n={n}"
            );

            // Top cyan bar covers exact full pixels [gx0, gx1) x [gx0, gx0 + t).
            for y in row.gx0..row.gx0 + row.t {
                for x in row.gx0..row.gx1 {
                    assert_eq!(
                        pixel(n, x, y),
                        CYAN_U32,
                        "top cyan bar pixel ({x},{y}) for n={n}"
                    );
                }
                assert_eq!(
                    pixel(n, row.gx0 - 1, y),
                    TILE_FILL_U32,
                    "left of top bar ({},{y}) for n={n}",
                    row.gx0 - 1
                );
                assert_eq!(
                    pixel(n, row.gx1, y),
                    TILE_FILL_U32,
                    "right of top bar ({},{y}) for n={n}",
                    row.gx1
                );
            }

            // Bottom green bar covers exact full pixels [gx0, gx1 - bevel) x [gx1 - t, gx1).
            for y in row.gx1 - row.t..row.gx1 {
                for x in row.gx0..row.gx1 - row.bevel {
                    assert_eq!(
                        pixel(n, x, y),
                        GREEN_U32,
                        "bottom green bar pixel ({x},{y}) for n={n}"
                    );
                }
                assert_eq!(
                    pixel(n, row.gx0 - 1, y),
                    TILE_FILL_U32,
                    "left of bottom bar ({},{y}) for n={n}",
                    row.gx0 - 1
                );
                assert_eq!(
                    pixel(n, row.gx1, y),
                    TILE_FILL_U32,
                    "right of bottom bar ({},{y}) for n={n}",
                    row.gx1
                );
            }

            // Bevel behaviour: absent for n <= 24, present for n >= 32.
            if row.bevel == 0 {
                assert_eq!(pixel(n, row.gx1 - 1, row.gx1 - row.t), GREEN_U32);
                assert_eq!(pixel(n, row.gx1 - 1, row.gx1 - 1), GREEN_U32);
            } else {
                // Top-right corner of the bevel bounding box is trimmed away to navy.
                assert_ne!(
                    pixel(n, row.gx1 - 1, row.gx1 - row.t),
                    GREEN_U32,
                    "bevel top-right trimmed for n={n}"
                );
                // Mid-right tip of the bevel contains green.
                let tip_y = row.gx1 - row.t / 2;
                let tip_px = pixel(n, row.gx1 - 1, tip_y).to_le_bytes();
                assert!(
                    tip_px[1] > TILE_FILL[1],
                    "bevel tip at ({},{tip_y}) has green for n={n}",
                    row.gx1 - 1
                );
            }

            // White diagonal spine hits exact full ink at the center.
            let diag_y = n / 2;
            let has_full_ink = (row.gx0..row.gx1).any(|x| pixel(n, x, diag_y) == INK_U32);
            assert!(
                has_full_ink,
                "diagonal has full white pixel at y={diag_y} for n={n}"
            );

            // Diagonal stays clear of the top-left and bottom-right navy pockets inside the Z.
            assert_eq!(
                pixel(n, row.gx0, row.gx0 + row.t),
                TILE_FILL_U32,
                "upper-left inner pocket navy for n={n}"
            );
            assert_eq!(
                pixel(n, row.gx1 - 1, row.gx1 - row.t - 1),
                TILE_FILL_U32,
                "lower-right inner pocket navy for n={n}"
            );
        }
    }

    #[test]
    fn size_16_matches_pixel_fitted_svg_grid() {
        // Verify against mark-16.svg:
        // <rect x="0.5" y="0.5" width="15" height="15" rx="3" fill="#0f2238" stroke="#487bb5" stroke-width="1"/>
        // <polygon points="10,5 13,5 6,11 3,11" fill="#f2f7ff"/>
        // <polygon points="3,3 13,3 13,5 3,5" fill="#5cbcde"/>
        // <polygon points="3,11 13,11 13,13 3,13" fill="#78ac19"/>
        let n = 16;

        // 1. All 4 outer corners are fully transparent.
        for (x, y) in [(0, 0), (15, 0), (0, 15), (15, 15)] {
            assert_eq!(pixel(n, x, y), 0, "corner ({x},{y}) must be transparent");
        }

        // 2. Straight rim edges (away from the r = 3.5 corner tangent) are exact #487bb5.
        for k in 4..=11 {
            assert_eq!(pixel(n, k, 0), RIM_SMALL_U32);
            assert_eq!(pixel(n, k, 15), RIM_SMALL_U32);
            assert_eq!(pixel(n, 0, k), RIM_SMALL_U32);
            assert_eq!(pixel(n, 15, k), RIM_SMALL_U32);
        }
        // Tangent pixels at k = 3 and k = 12 span x = 3.5 / 12.5 and stay pure rim RGB.
        for (x, y) in [
            (3, 0),
            (12, 0),
            (3, 15),
            (12, 15),
            (0, 3),
            (0, 12),
            (15, 3),
            (15, 12),
        ] {
            let px = pixel(n, x, y).to_le_bytes();
            assert_eq!([px[0], px[1], px[2]], TILE_RIM_SMALL);
            assert!(px[3] >= 254, "tangent rim pixel ({x},{y}) alpha={}", px[3]);
        }

        // 3. Outer corner arc pixels have rim colour with partial alpha (antialiased).
        for (x, y) in [
            (1, 0),
            (2, 0),
            (13, 0),
            (14, 0),
            (0, 1),
            (0, 2),
            (15, 1),
            (15, 2),
            (1, 15),
            (2, 15),
            (13, 15),
            (14, 15),
            (0, 13),
            (0, 14),
            (15, 13),
            (15, 14),
        ] {
            let px = pixel(n, x, y).to_le_bytes();
            assert!(
                px[3] > 0 && px[3] < 255,
                "corner ({x},{y}) must be AA, got {px:?}"
            );
            assert_eq!(
                [px[0], px[1], px[2]],
                TILE_RIM_SMALL,
                "corner ({x},{y}) pure rim RGB"
            );
        }

        // 4. Exact top cyan bar [3..13) x [3..5) and bottom green bar [3..13) x [11..13).
        for y in 3..5 {
            for x in 3..13 {
                assert_eq!(pixel(n, x, y), CYAN_U32);
            }
        }
        for y in 11..13 {
            for x in 3..13 {
                assert_eq!(pixel(n, x, y), GREEN_U32);
            }
        }

        // 5. Straight navy margins around the bars are exact #0f2238 with zero bleed.
        //    (x = 3, 12 at y = 1, 14 and y = 3, 12 at x = 1, 14 touch the r_in = 2.5 corner arc.)
        for x in 4..=11 {
            assert_eq!(pixel(n, x, 1), TILE_FILL_U32);
            assert_eq!(pixel(n, x, 14), TILE_FILL_U32);
        }
        for x in 3..13 {
            assert_eq!(pixel(n, x, 2), TILE_FILL_U32);
            assert_eq!(pixel(n, x, 13), TILE_FILL_U32);
        }
        for y in 4..=11 {
            assert_eq!(pixel(n, 1, y), TILE_FILL_U32);
            assert_eq!(pixel(n, 14, y), TILE_FILL_U32);
        }
        for y in 3..13 {
            assert_eq!(pixel(n, 2, y), TILE_FILL_U32);
            assert_eq!(pixel(n, 13, y), TILE_FILL_U32);
        }

        // 6. Diagonal polygon (10,5)-(13,5)-(6,11)-(3,11): exact rotational symmetry
        //    and full white interior pixels at (8,7) and (7,8).
        assert_eq!(pixel(n, 8, 7), INK_U32);
        assert_eq!(pixel(n, 7, 8), INK_U32);
        for y in 5..11 {
            for x in 3..13 {
                assert_eq!(
                    pixel(n, x, y),
                    pixel(n, 15 - x, 15 - y),
                    "180-deg diagonal symmetry at ({x},{y})"
                );
                let px = pixel(n, x, y).to_le_bytes();
                assert_eq!(px[3], 255, "opaque interior at ({x},{y})");
            }
        }
    }

    #[test]
    fn intermediate_dpi_sizes_follow_formula_cleanly() {
        for n in [18, 22, 28, 36, 44, 56, 72, 112] {
            let s = spec(n);
            assert!(s.gx0 > s.m + s.rim, "margin inside rim for n={n}");
            assert!(
                s.gx0 + s.t < s.gx1 - s.t,
                "positive diagonal height for n={n}"
            );
            assert_eq!(pixel(n, 0, 0), 0, "corner transparent for n={n}");
            assert_eq!(
                pixel(n, n / 2, s.gx0),
                CYAN_U32,
                "cyan top bar for intermediate n={n}"
            );
            assert_eq!(
                pixel(n, s.gx0, s.gx1 - 1),
                GREEN_U32,
                "green bottom bar for intermediate n={n}"
            );
            let expected_rim = if n < 40 { RIM_SMALL_U32 } else { RIM_LARGE_U32 };
            assert_eq!(
                pixel(n, n / 2, s.m),
                expected_rim,
                "rim colour for intermediate n={n}"
            );
            assert!(
                (s.gx0..s.gx1).any(|x| pixel(n, x, n / 2) == INK_U32),
                "white diagonal present for intermediate n={n}"
            );
        }
        assert_eq!(pixel(0, 0, 0), 0);
        assert_eq!(pixel(16, -1, 0), 0);
        assert_eq!(pixel(16, 16, 0), 0);
    }

    #[test]
    fn formulas_agree_with_large_table_rows() {
        // Confirm the n >= 40 formula matches every large precomputed table row.
        for n in [40, 48, 64, 96, 128, 256] {
            let table = spec(n);
            let nf = f64::from(n);
            let m = (0.046875 * nf).round_ties_even() as i32;
            let rim = ((0.0234375 * nf).round_ties_even() as i32).max(1);
            let r = (0.2109375 * nf).round_ties_even();
            let gx0 = (0.21875 * nf).round_ties_even() as i32;
            let gx1 = n - gx0;
            let t = ((0.125 * nf).round_ties_even() as i32).max(2);
            let bevel = (0.45 * f64::from(t)).round_ties_even() as i32;
            let wd = solve_wd(
                f64::from(gx1 - gx0),
                f64::from(gx1 - gx0 - 2 * t),
                f64::from(t),
            );
            assert_eq!(table.m, m, "m for n={n}");
            assert_eq!(table.rim, rim, "rim for n={n}");
            assert_eq!(table.r, r, "r for n={n}");
            assert_eq!(table.gx0, gx0, "gx0 for n={n}");
            assert_eq!(table.gx1, gx1, "gx1 for n={n}");
            assert_eq!(table.t, t, "t for n={n}");
            assert_eq!(table.bevel, bevel, "bevel for n={n}");
            assert_eq!(table.wd, wd, "wd for n={n}");
        }
    }
}
