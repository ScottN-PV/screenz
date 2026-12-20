use super::*;
use crate::library::paint::Surface;
use windows::Win32::Graphics::Gdi::DT_LEFT;

fn pixel(c: u32) -> [u8; 4] {
    (c | 0xff000000).to_le_bytes()
}
fn ink(c: u32) -> u32 {
    if matches!(c, 0xffbf57 | 0xffffff) {
        0x111827
    } else {
        0xffffff
    }
}
struct Metrics {
    pad: i32,
    line: i32,
    w: i32,
    h: i32,
}
fn measure(m: &Mark) -> Result<Metrics> {
    let mut dc = Surface::label(1, 1)?;
    let font = m.style.font();
    let pad = font / 2;
    let mut line = 0;
    let mut width = 0;
    let mut count = 0;
    for t in m.text.split('\n') {
        let (w, h) = dc.extent(t, font, 600)?;
        width = width.max(w);
        line = line.max(h);
        count += 1;
    }
    let w = width + 2 * pad + 2;
    let h = line * count + 2 * pad;
    if i64::from(w) * i64::from(h) > 8_000_000 {
        return Err("label too large".into());
    }
    Ok(Metrics { pad, line, w, h })
}

pub fn fit_text(m: &mut Mark, area: Area, keep_size: bool) -> Result<()> {
    let size = measure(m)?;
    if size.w > area.w || size.h > area.h {
        return Err("text does not fit inside the crop".into());
    }
    let r = m.rect();
    let w = if keep_size {
        r.w.clamp(size.w, area.w)
    } else {
        size.w
    };
    let h = if keep_size {
        r.h.clamp(size.h, area.h)
    } else {
        size.h
    };
    m.set_rect(Area::new(
        r.x.clamp(area.x, area.right() - w),
        r.y.clamp(area.y, area.bottom() - h),
        w,
        h,
    ));
    Ok(())
}
fn label(m: &Mark, size: Metrics) -> Result<Bgra8Image> {
    let Metrics { pad, line, w, h } = size;
    let mut s = Surface::label(w, h)?;
    let color = m.style.rgb();
    s.fill(Area::new(0, 0, w, h), color, 0);
    for (i, t) in m.text.split('\n').enumerate() {
        let y = pad + i as i32 * line;
        s.text(
            Area::new(pad, y, w - 2 * pad, line),
            t,
            m.style.font(),
            ink(color),
            600,
            DT_LEFT,
        );
    }
    s.snapshot()
}

#[cfg(test)]
pub(super) mod probes {
    thread_local! {pub static MEANS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};}
}
fn mean(image: &Bgra8Image, r: Area) -> [u8; 4] {
    #[cfg(test)]
    probes::MEANS.set(probes::MEANS.get() + 1);
    let mut sums = [0u64; 3];
    for y in r.y..r.bottom() {
        let row = &image.row(y as u32)[r.x as usize * 4..r.right() as usize * 4];
        for p in row.as_chunks::<4>().0 {
            for i in 0..3 {
                sums[i] += u64::from(p[i])
            }
        }
    }
    let n = (r.w * r.h) as u64;
    if n < 144 {
        return pixel(0x394659);
    }
    let [b, g, r] = sums.map(|v| ((v / n) as u8 & 0xe0) + 16);
    [b, g, r, 255]
}

struct Layer {
    mark: Mark,
    rect: Area,
    mask: Option<[u8; 4]>,
    text: Option<Bgra8Image>,
}
pub struct Render<'a> {
    image: &'a Bgra8Image,
    pub region: Area,
    layers: Vec<Layer>,
}
impl<'a> Render<'a> {
    pub fn new(image: &'a Bgra8Image, doc: &Doc) -> Result<Self> {
        Self::prepare(image, doc, |r| mean(image, r))
    }
    pub(super) fn preview(
        image: &'a Bgra8Image,
        doc: &Doc,
        cache: &mut Vec<(Area, [u8; 4])>,
    ) -> Result<Self> {
        let previous = std::mem::take(cache);
        Self::prepare(image, doc, |r| {
            let color = previous
                .iter()
                .find_map(|(a, c)| (*a == r).then_some(*c))
                .unwrap_or_else(|| mean(image, r));
            cache.push((r, color));
            color
        })
    }
    fn prepare(
        image: &'a Bgra8Image,
        doc: &Doc,
        mut blur: impl FnMut(Area) -> [u8; 4],
    ) -> Result<Self> {
        let full = Area::new(0, 0, image.width() as i32, image.height() as i32);
        if !doc.valid(full) {
            return Err("invalid edit geometry".into());
        }
        let region = doc.region(full);
        let mut layers = Vec::new();
        let mut label_pixels = 0i64;
        for m in doc
            .0
            .iter()
            .filter(|m| !matches!(m.tool, Tool::Blur | Tool::Crop))
            .chain(doc.0.iter().filter(|m| m.tool == Tool::Blur))
        {
            let rect = m.rect();
            let mut layer = Layer {
                mark: m.clone(),
                rect,
                mask: None,
                text: None,
            };
            if m.tool == Tool::Blur {
                let Some(r) = intersect(region, rect) else {
                    continue;
                };
                layer.rect = r;
                layer.mask = Some(blur(r));
            } else if m.tool == Tool::Text {
                let size = measure(m)?;
                if size.w > rect.w || size.h > rect.h {
                    return Err("label smaller than its text".into());
                }
                label_pixels += i64::from(size.w) * i64::from(size.h);
                if label_pixels > 8_000_000 {
                    return Err("too many label pixels".into());
                }
                layer.text = Some(label(m, size)?);
            }
            layers.push(layer);
        }
        Ok(Self {
            image,
            region,
            layers,
        })
    }
    // All coordinates stay relative to the original until this final row pass.
    pub fn row(&self, y: u32, dst: &mut [u8]) {
        let area = self.region;
        let y = y as i32 + area.y;
        dst.copy_from_slice(
            &self.image.row(y as u32)[area.x as usize * 4..area.right() as usize * 4],
        );
        let pixels = dst.as_chunks_mut::<4>().0;
        for layer in &self.layers {
            let m = &layer.mark;
            let r = layer.rect;
            let stroke = m.style.stroke();
            let border = if m.tool == Tool::Arrow {
                stroke * 4 + 2
            } else {
                0
            };
            if y < r.y - border || y >= r.bottom() + border {
                continue;
            }
            let first = (r.x - border).max(area.x);
            let end = (r.right() + border).min(area.right());
            if first >= end {
                continue;
            }
            let part = &mut pixels[(first - area.x) as usize..(end - area.x) as usize];
            let color = pixel(m.style.rgb());
            let bgr = [color[0], color[1], color[2]];
            if let Some(avg) = layer.mask {
                // Every block uses one coarse mean. No local contrast survives.
                let block = (r.w.min(r.h) / 4).max(12);
                for (i, p) in part.iter_mut().enumerate() {
                    let shade = if ((i as i32 / block) + (y - r.y) / block) % 2 == 0 {
                        0
                    } else {
                        8
                    };
                    *p = [avg[0] + shade, avg[1] + shade, avg[2] + shade, 255];
                }
            } else if let Some(text) = &layer.text {
                let rad = (stroke * 2).min(r.w / 2).min(r.h / 2) as f32;
                let hw = r.w as f32 * 0.5;
                let hh = r.h as f32 * 0.5;
                let ly = y - r.y;
                let py = ly as f32 + 0.5 - hh;
                for (i, p) in part.iter_mut().enumerate() {
                    let x = first + i as i32 - r.x;
                    let a = crate::shapes::cov_u8(crate::shapes::sd_rounded_box(
                        x as f32 + 0.5 - hw,
                        py,
                        hw,
                        hh,
                        rad,
                    ));
                    if a == 0 {
                        continue;
                    }
                    let src = if x < text.width() as i32 && ly < text.height() as i32 {
                        let t = &text.row(ly as u32)[x as usize * 4..][..3];
                        [t[0], t[1], t[2]]
                    } else {
                        bgr
                    };
                    crate::shapes::blend_u8(p, src, a);
                }
            } else if m.tool == Tool::Box {
                if y < r.y + stroke || y >= r.bottom() - stroke {
                    part.fill(color)
                } else {
                    for (i, p) in part.iter_mut().enumerate() {
                        let x = first + i as i32;
                        if x < r.x + stroke || x >= r.right() - stroke {
                            *p = color
                        }
                    }
                }
            } else if m.tool == Tool::Arrow {
                let geom = crate::shapes::ArrowGeom::new(
                    m.a.0 as f32 + 0.5,
                    m.a.1 as f32 + 0.5,
                    m.b.0 as f32 + 0.5,
                    m.b.1 as f32 + 0.5,
                    stroke as f32,
                );
                let py = y as f32 + 0.5;
                if let Some((rx0, rx1)) = geom.row_x_range(py) {
                    let sx0 = rx0.max(first);
                    let sx1 = rx1.min(end);
                    for x in sx0..sx1 {
                        let a = crate::shapes::cov_u8(geom.sd(x as f32 + 0.5, py));
                        crate::shapes::blend_u8(&mut part[(x - first) as usize], bgr, a);
                    }
                }
            }
        }
    }
    pub fn thumbnail(&self) -> Result<Bgra8Image> {
        let r = self.region;
        let scale = (480. / r.w as f64).min(288. / r.h as f64).min(1.);
        self.scaled(
            (r.w as f64 * scale).round().max(1.) as u32,
            (r.h as f64 * scale).round().max(1.) as u32,
        )
    }
    pub fn scaled(&self, w: u32, h: u32) -> Result<Bgra8Image> {
        let target = Area::new(0, 0, w as i32, h as i32);
        self.project(target, target)
    }
    pub fn project(&self, target: Area, visible: Area) -> Result<Bgra8Image> {
        let (w, h) = (visible.w as u32, visible.h as u32);
        let (x0, y0) = (
            (visible.x - target.x) as u32,
            (visible.y - target.y) as usize,
        );
        let mut out = Bgra8Image::new_zeroed(w, h)?;
        let mut row0 = vec![0; self.region.w as usize * 4];
        let mut row1 = vec![0; row0.len()];
        // Interpolate only after redaction and clipping. Bound the scratch space to two rows.
        fn sample(index: usize, src: i32, dst: i32) -> (usize, usize, u32) {
            let pos = (((2 * index + 1) as i64 * src as i64 * 128 / dst as i64) - 128)
                .clamp(0, (src - 1) as i64 * 256);
            let lo = pos as usize / 256;
            (lo, (lo + 1).min(src as usize - 1), pos as u32 & 255)
        }
        let xmap: Vec<_> = (0..w)
            .map(|x| sample((x + x0) as usize, self.region.w, target.w))
            .collect();
        let has_alpha = crate::library::paint::has_meaningful_alpha(self.image);
        for (y, row) in out
            .pixels_mut()
            .chunks_exact_mut(w as usize * 4)
            .enumerate()
        {
            let (top, bottom, fy) = sample(y + y0, self.region.h, target.h);
            if self.region.w == target.w && self.region.h == target.h {
                if w == target.w as u32 {
                    self.row(top as u32, row)
                } else {
                    self.row(top as u32, &mut row0);
                    row.copy_from_slice(&row0[x0 as usize * 4..(x0 + w) as usize * 4]);
                }
                continue;
            }
            self.row(top as u32, &mut row0);
            self.row(bottom as u32, &mut row1);
            let a = row0.as_chunks::<4>().0;
            let b = row1.as_chunks::<4>().0;
            if has_alpha {
                let wy0 = 256 - fy;
                for (p, &(l, r, fx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&xmap) {
                    let wx0 = 256 - fx;
                    let w00 = wx0 * wy0;
                    let w10 = fx * wy0;
                    let w01 = wx0 * fy;
                    let w11 = fx * fy;
                    let a00 = u32::from(a[l][3]);
                    let a10 = u32::from(a[r][3]);
                    let a01 = u32::from(b[l][3]);
                    let a11 = u32::from(b[r][3]);
                    let alpha = (a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11 + 32768) >> 16;
                    let Some(nz_alpha) = std::num::NonZeroU32::new(alpha) else {
                        *p = [0, 0, 0, 0];
                        continue;
                    };
                    for c in 0..3 {
                        let premul = ((u64::from(a[l][c]) * u64::from(a00) * u64::from(w00)
                            + u64::from(a[r][c]) * u64::from(a10) * u64::from(w10)
                            + u64::from(b[l][c]) * u64::from(a01) * u64::from(w01)
                            + u64::from(b[r][c]) * u64::from(a11) * u64::from(w11)
                            + 32768)
                            >> 16) as u32;
                        p[c] = ((premul + nz_alpha.get() / 2) / nz_alpha).min(255) as u8;
                    }
                    p[3] = nz_alpha.get().min(255) as u8;
                }
            } else {
                for (p, &(l, r, fx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&xmap) {
                    for c in 0..3 {
                        let u = a[l][c] as u32 * (256 - fx) + a[r][c] as u32 * fx;
                        let v = b[l][c] as u32 * (256 - fx) + b[r][c] as u32 * fx;
                        p[c] = ((u * (256 - fy) + v * fy + 32768) >> 16) as u8;
                    }
                    p[3] = 255;
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{
        codec::{Codec, Format},
        files::Temp,
    };
    use std::{fs, fs::File};
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

    #[test]
    fn redaction_discards_patterns_and_crop_excludes_all_outside_samples() {
        let mut a = Bgra8Image::new_zeroed(100, 100).unwrap();
        let mut b = a.clone();
        for y in 0..100 {
            for x in 0..100 {
                let i = (100 * y + x) * 4;
                let inside = (10..90).contains(&x) && (10..90).contains(&y);
                a.pixels_mut()[i..i + 4].copy_from_slice(&pixel(if inside && x % 2 == 0 {
                    0xffffff
                } else {
                    0
                }));
                b.pixels_mut()[i..i + 4].copy_from_slice(&pixel(if !inside || y % 2 == 0 {
                    0xffffff
                } else {
                    0
                }));
            }
        }
        let style = Style { width: 2, color: 1 };
        let mut d = Doc(vec![
            Mark::new(Tool::Blur, (0, 0), (99, 99), style),
            Mark::new(Tool::Crop, (89, 89), (10, 10), style),
        ]);
        let x = Render::new(&a, &d).unwrap().thumbnail().unwrap();
        let y = Render::new(&b, &d).unwrap().thumbnail().unwrap();
        assert_eq!((x.width(), x.height()), (80, 80));
        assert!(x == y);
        assert!(
            x.pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0] > 16 && p[0] < 240)
        );
        d.0[1].a.0 = 100;
        assert!(Render::new(&a, &d).is_err());
        d.0[1].a.0 = -1;
        assert!(Render::new(&a, &d).is_err());
    }
    #[test]
    fn tall_output_has_one_row_buffer_and_a_bounded_thumbnail() {
        let image = Bgra8Image::new_zeroed(44, 60000).unwrap();
        let doc = Doc(vec![Mark::new(
            Tool::Box,
            (1, 59990),
            (43, 59999),
            Style { color: 0, width: 1 },
        )]);
        let r = Render::new(&image, &doc).unwrap();
        assert_eq!(r.thumbnail().unwrap().height(), 288);
        let mut buf = [0; 176];
        r.row(59999, &mut buf);
        assert_eq!(&buf[4..8], &pixel(COLORS[0]));
        let temp = Temp::new();
        let dest = temp.0.join("tall.png");
        let codec = Codec::new().unwrap();
        codec
            .write_edit(&File::create(&dest).unwrap(), Format::Png, &r)
            .unwrap();
        drop(image);
        let decoded = codec.decode(&fs::read(dest).unwrap(), false).unwrap();
        assert_eq!(decoded.height(), 60000);
        assert_eq!(&decoded.row(59999)[4..8], &pixel(COLORS[0]));
    }
    #[test]
    fn strips_thumbnail_and_view_match_with_fresh_metadata() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 181,
            height: 178,
        };
        let mut image = Bgra8Image::new_zeroed(181, 178).unwrap();
        image.pixels_mut().fill(255);
        folder.save(key, &image, &codec, u64::MAX).unwrap();
        let original = folder.read(key, false).unwrap();
        let st = Style { color: 2, width: 0 };
        let mut text = Mark::new(Tool::Text, (10, 23), (103, 85), st);
        text.text = "Hello
world"
            .into();
        let doc = Doc(vec![
            Mark::new(Tool::Crop, (5, 9), (170, 165), st),
            Mark::new(Tool::Box, (9, 11), (125, 150), st),
            Mark::new(Tool::Arrow, (141, 72), (68, 15), st),
            text,
            Mark::new(Tool::Blur, (27, 50), (84, 112), st),
        ]);
        save(&folder, key, &doc, Some(&image)).unwrap();
        assert_eq!(original, folder.read(key, false).unwrap());
        assert_eq!(load(&folder, key).doc, doc);
        let render = Render::new(&image, &doc).unwrap();
        let view = render.scaled(166, 157).unwrap();
        let thumb = codec
            .decode(&folder.read(key, true).unwrap(), true)
            .unwrap();
        assert!(view == thumb);
        let path = dir.0.join("strip");
        for format in [Format::Png, Format::Bmp, Format::Jpg] {
            codec
                .write_edit(&File::create(&path).unwrap(), format, &render)
                .unwrap();
            let bytes = fs::read(&path).unwrap();
            assert!(
                !bytes
                    .windows(4)
                    .any(|k| matches!(k, b"eXIf" | b"tEXt" | b"Exif" | b"iTXt"))
            );
            let decoded = codec.decode(&bytes, false).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (166, 157));
            if format != Format::Jpg {
                assert!(view == decoded)
            }
        }
    }
}
