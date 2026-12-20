use super::{commands::corners, render::Render, *};
use crate::library::{layout::Grid, paint::Surface};
use windows::Win32::Graphics::Gdi::*;

pub struct Backing {
    source: std::sync::Weak<Bgra8Image>,
    means: Vec<(Area, [u8; 4])>,
    doc: Doc,
    map: Map,
    r: Area,
    surface: Surface,
    shaded: Option<Surface>,
}

impl Editor {
    pub fn paint_canvas(
        &self,
        s: &mut Surface,
        g: &Grid,
        map: Map,
        area: Area,
        img: &Arc<Bgra8Image>,
    ) -> Result<()> {
        let Some(visible) = intersect(map.target, area) else {
            return Ok(());
        };
        let mut backing = self.backing.borrow_mut();
        let mut doc = self.changes.doc.clone();
        if self.tool == Tool::Crop {
            doc.0.retain(|m| m.tool != Tool::Crop)
        }
        if self.dragging()
            && self.tool != Tool::Crop
            && let Some(i) = self.selected
            && doc.0[i].tool != Tool::Blur
        {
            doc.0.remove(i);
        }
        // Weak identity also invalidates the backing on a replacement of the same size.
        let same_source = backing
            .as_ref()
            .is_some_and(|b| std::ptr::eq(b.source.as_ptr(), Arc::as_ptr(img)));
        if !same_source
            || backing
                .as_ref()
                .is_none_or(|b| b.doc != doc || b.map != map || b.r != visible)
        {
            let mut means = backing
                .as_mut()
                .filter(|b| same_source && b.map.image == map.image)
                .map(|b| std::mem::take(&mut b.means))
                .unwrap_or_default();
            let bg = Surface::new(visible.w, visible.h)?;
            bg.fill(
                Area::new(0, 0, visible.w, visible.h),
                crate::library::paint::BG,
                0,
            );
            if doc.0.is_empty() {
                bg.image(map.target.offset(-visible.x, -visible.y), img);
            } else {
                let render = Render::preview(img, &doc, &mut means)?;
                let projected = render.project(map.target, visible)?;
                bg.image(Area::new(0, 0, visible.w, visible.h), &projected);
            }
            *backing = Some(Backing {
                source: Arc::downgrade(img),
                means,
                doc,
                map,
                r: visible,
                surface: bg,
                shaded: None,
            });
        }
        if let Some(b) = &mut *backing {
            let crop = self.active().filter(|m| m.tool == Tool::Crop);
            if self.tool == Tool::Crop && b.shaded.is_none() {
                let shade = Surface::new(visible.w, visible.h)?;
                shade.fill(Area::new(0, 0, visible.w, visible.h), 0x041122, 0);
                unsafe {
                    let _ = GdiFlush();
                    AlphaBlend(
                        shade.dc,
                        0,
                        0,
                        visible.w,
                        visible.h,
                        b.surface.dc,
                        0,
                        0,
                        visible.w,
                        visible.h,
                        BLENDFUNCTION {
                            SourceConstantAlpha: 90,
                            ..Default::default()
                        },
                    )
                    .ok()?;
                }
                shade.mark_gdi_dirty();
                b.shaded = Some(shade);
            } else if self.tool != Tool::Crop {
                b.shaded = None;
            }
            let blit =
                |src: &Surface, r: Area| s.blit_from(src, r, r.x - visible.x, r.y - visible.y);
            if let (Some(m), Some(shade)) = (crop, &b.shaded) {
                blit(shade, visible)?;
                if let Some(inner) = intersect(map.rect(m.rect()), visible) {
                    blit(&b.surface, inner)?;
                }
            } else {
                blit(&b.surface, visible)?;
            }
        }
        let d = |n| g.dp(n);
        if let Some(m) = self.active() {
            let r = map.rect(m.rect());
            let w_f = (m.style.stroke() as f32 * map.target.w as f32 / map.image.w.max(1) as f32)
                .max(1.0);
            let blue = 0x54a5ff;
            if m.tool == Tool::Crop {
                s.stroke_rect(r, 0xffffff, 0.0, d(2).max(2) as f32);
            } else if self.dragging() {
                match m.tool {
                    Tool::Arrow => {
                        let a = map.screen(m.a);
                        let b = map.screen(m.b);
                        s.fill_arrow(
                            (a.0 as f32 + 0.5, a.1 as f32 + 0.5),
                            (b.0 as f32 + 0.5, b.1 as f32 + 0.5),
                            w_f.max(3.0),
                            m.style.rgb(),
                        );
                        return Ok(());
                    }
                    Tool::Blur => s.fill(r, 0x526b83, 0),
                    Tool::Text => {
                        let rad = (w_f * 2.0).min(r.w as f32 * 0.5).min(r.h as f32 * 0.5);
                        s.stroke_rect(r, m.style.rgb(), rad, d(2).max(2) as f32);
                    }
                    _ => s.stroke_rect(r, m.style.rgb(), 0.0, w_f),
                }
            }
            if m.tool != Tool::Arrow && m.tool != Tool::Crop {
                s.stroke_rect(r.inset(-d(2)), blue, 0.0, d(1).max(1) as f32);
            }
            for corner in corners(m) {
                let (x, y) = map.screen(corner);
                let outer_r = d(5).max(4) as f32;
                let inner_r = (outer_r - d(1).max(1) as f32).max(2.0);
                s.fill_circle(x as f32 + 0.5, y as f32 + 0.5, outer_r, 0x2460cf);
                s.fill_circle(x as f32 + 0.5, y as f32 + 0.5, inner_r, 0xffffff);
            }
        }
        Ok(())
    }
}

#[test]
fn pan_reuses_blur_cache() {
    use super::render::probes::MEANS;
    use crate::library::canvas::Canvas;
    let k = Key {
        ticks: 1,
        width: 360,
        height: 900,
    };
    let mut e = Editor::new(k, Doc::default());
    e.changes.apply(Doc(vec![Mark::new(
        Tool::Blur,
        (0, 0),
        (359, 899),
        e.style,
    )]));
    let mut g = Grid::default();
    g.layout(800, 600, 120);
    let mut s = Surface::new(200, 200).unwrap();
    let mut c = Canvas {
        actual: true,
        ..Default::default()
    };
    let area = Area::new(0, 0, 200, 200);
    let img = Arc::new(Bgra8Image::new_zeroed(360, 900).unwrap());
    MEANS.set(0);
    for y in [0, 40, 90] {
        c.pan.1 = y;
        e.paint_canvas(&mut s, &g, e.map(&c, area), area, &img)
            .unwrap();
    }
    assert_eq!(MEANS.get(), 1);
    e.changes.doc.0[0].a.1 = 25;
    e.paint_canvas(&mut s, &g, e.map(&c, area), area, &img)
        .unwrap();
    assert_eq!(MEANS.get(), 2);
    e.changes
        .doc
        .0
        .push(Mark::new(Tool::Crop, (5, 5), (350, 880), e.style));
    e.paint_canvas(&mut s, &g, e.map(&c, area), area, &img)
        .unwrap();
    assert_eq!(MEANS.get(), 3);
    let mut replacement = Bgra8Image::new_zeroed(360, 900).unwrap();
    replacement.pixels_mut().fill(255);
    e.paint_canvas(&mut s, &g, e.map(&c, area), area, &Arc::new(replacement))
        .unwrap();
    assert_eq!(MEANS.get(), 4);
    assert!(s.pixels().row(100)[400] >= 230);
}
