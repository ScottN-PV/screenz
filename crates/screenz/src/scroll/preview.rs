use super::{
    Result, Stitcher,
    hud::{Layout, Plane, TEAL},
};
use crate::{
    geometry::scaled,
    library::{layout::Area, paint::Surface},
};
use screenz_core::Bgra8Image;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Gdi::DT_LEFT;
use windows::Win32::{
    Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, SetEvent},
    UI::WindowsAndMessaging::*,
};

const NAVY: u32 = 0x0f2238;
const KEY: u32 = 0x010101;
const PERIOD: Duration = Duration::from_millis(100);

pub(super) struct Preview {
    transfer: Arc<Transfer>,
    worker: Option<JoinHandle<()>>,
    panel: Panel,
    due: Instant,
    pending: bool,
}
impl Preview {
    pub fn new(layout: Layout) -> Result<Option<Self>> {
        let Some(area) = layout.preview else {
            return Ok(None);
        };
        let panel = Panel::new(area, layout.dpi)?;
        let wake =
            unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0) };
        let transfer = Arc::new(Transfer {
            wake,
            latest: Mutex::new((panel.image.clone(), false)),
            stop: AtomicBool::new(false),
            #[cfg(test)]
            shown: AtomicBool::new(false),
        });
        let receiver = transfer.clone();
        let viewport = panel.viewport;
        let worker = thread::Builder::new()
            .name("Screenz preview".into())
            .spawn(move || {
                if let Err(e) = receiver.paint(area, viewport, layout.dpi) {
                    crate::log::recovered(format!("scroll preview paint: {e}"));
                }
            })?;
        Ok(Some(Self {
            transfer,
            worker: Some(worker),
            panel,
            due: Instant::now(),
            pending: true,
        }))
    }
    pub fn prepare(&mut self, s: &Stitcher, joined: bool, undo: bool, now: Instant) -> bool {
        self.pending |= joined || undo;
        if !self.pending || (!undo && now < self.due) {
            return false;
        }
        self.pending = false;
        self.due = now + PERIOD;
        self.panel.scale(s, undo);
        true
    }
    pub fn present(&self) -> Result<()> {
        let mut slot = self
            .transfer
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        slot.0
            .pixels_mut()
            .copy_from_slice(self.panel.image.pixels());
        slot.1 = true;
        drop(slot);
        self.transfer.signal()
    }
    #[cfg(test)]
    pub fn shown(&self) -> bool {
        self.transfer.shown.load(Ordering::Acquire)
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        self.transfer.stop.store(true, Ordering::Release);
        let _ = self.transfer.signal();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Only the reduced bitmap crosses threads. The worker swaps it out before GDI calls.
struct Transfer {
    wake: OwnedHandle,
    latest: Mutex<(Bgra8Image, bool)>,
    stop: AtomicBool,
    #[cfg(test)]
    shown: AtomicBool,
}
impl Transfer {
    fn signal(&self) -> Result<()> {
        unsafe {
            SetEvent(HANDLE(self.wake.as_raw_handle()))?;
        }
        Ok(())
    }
    fn paint(&self, area: Area, viewport: Area, dpi: u32) -> Result<()> {
        let plane = Plane::new(area, true, true)?;
        let surface = decorate(area, dpi)?;
        let mut current = Bgra8Image::new_zeroed(viewport.w as u32, viewport.h as u32)?;
        let handles = [HANDLE(self.wake.as_raw_handle())];
        let mut msg = MSG::default();
        while !self.stop.load(Ordering::Acquire) {
            let wait = unsafe {
                MsgWaitForMultipleObjectsEx(Some(&handles), 1000, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            if wait == WAIT_FAILED {
                return Err(windows::core::Error::from_thread().into());
            }
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            if wait == WAIT_OBJECT_0 {
                let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
                if !slot.1 {
                    continue;
                }
                std::mem::swap(&mut slot.0, &mut current);
                slot.1 = false;
                drop(slot);
                surface.image(viewport, &current);
                surface.mask_rounded(viewport, NAVY, scaled(6, dpi) as f32);
                surface.apply_rounded_alpha(
                    Area::new(0, 0, area.w, area.h),
                    scaled(12, dpi) as f32,
                    Some((TEAL, scaled(1, dpi).max(1) as f32)),
                );
                plane.paint_alpha(&surface, 0)?;
                #[cfg(test)]
                self.shown.store(
                    unsafe { IsWindowVisible(plane.hwnd).as_bool() },
                    Ordering::Release,
                );
            }
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return Ok(());
                    }
                    DispatchMessageW(&msg);
                }
            }
        }
        Ok(())
    }
}

fn decorate(area: Area, dpi: u32) -> Result<Surface> {
    let d = |n| scaled(n, dpi);
    let mut surface = Surface::new(area.w, area.h)?;
    let a = Area::new(0, 0, area.w, area.h);
    surface.fill(a, KEY, 0);
    surface.fill(a, NAVY, d(12));
    surface.stroke_rect(a, TEAL, d(12) as f32, d(1).max(1) as f32);
    let dot_r = d(7) as f32 * 0.5;
    surface.fill_circle(d(11) as f32 + dot_r, d(12) as f32 + dot_r, dot_r, 0x5cbcde);
    surface.text(
        Area::new(d(24), d(3), d(105), d(24)),
        "Preview",
        d(13),
        0xf4faff,
        600,
        DT_LEFT,
    );
    Ok(surface)
}

struct Panel {
    viewport: Area,
    image: Bgra8Image,
    samples: Vec<(usize, usize)>,
    tags: Vec<Option<(i32, i32, u64, u64)>>,
    first: i32,
    last: i32,
    top: bool,
    origin: i32,
}
impl Panel {
    fn new(area: Area, dpi: u32) -> Result<Self> {
        let d = |n| scaled(n, dpi);
        let view = Area::new(d(7), d(30), area.w - d(7) * 2, area.h - d(30) - d(7));
        let mut image = Bgra8Image::new_zeroed(view.w as u32, view.h as u32)?;
        for px in image.pixels_mut().as_chunks_mut::<4>().0 {
            *px = [0x38, 0x22, 0x0f, 255]
        }
        Ok(Self {
            viewport: view,
            image,
            samples: Vec::with_capacity(view.w as usize),
            tags: vec![None; view.h as usize],
            first: 0,
            last: 0,
            top: false,
            origin: 0,
        })
    }
    fn scale(&mut self, s: &Stitcher, undo: bool) -> usize {
        let rows = s.assembled();
        let first = s.first_row();
        let last = first + s.height() as i32;
        let w = rows.width() as i64;
        let pw = self.viewport.w as i64;
        let ph = self.viewport.h;
        // The source width stays fixed for the session.
        if self.samples.is_empty() {
            self.samples.extend((0..pw).map(|x| {
                (
                    ((x * w + w / 4) / pw) as usize,
                    ((x * w + 3 * w / 4) / pw) as usize,
                )
            }));
        }
        if first != self.first {
            self.top = true;
        } else if last != self.last {
            self.top = false;
        }
        self.first = first;
        self.last = last;
        let start = (first as i64 * pw).div_euclid(w) as i32;
        let end = ((last as i64 * pw + w - 1) / w) as i32;
        let origin = if self.top {
            start
        } else {
            (end - ph).max(start)
        };
        let delta = origin - self.origin;
        let stride = pw as usize * 4;
        let dest = self.image.pixels_mut();
        if undo || delta.abs() >= ph {
            self.tags.fill(None);
            for px in dest.as_chunks_mut::<4>().0 {
                *px = [0x38, 0x22, 0x0f, 255];
            }
        } else if delta != 0 {
            let from = delta.max(0) as usize;
            let to = (-delta).max(0) as usize;
            let n = (ph - delta.abs()) as usize;
            self.tags.copy_within(from..from + n, to);
            dest.copy_within(from * stride..(from + n) * stride, to * stride);
            let gap = if delta > 0 { n..ph as usize } else { 0..to };
            self.tags[gap.clone()].fill(None);
            for px in dest[gap.start * stride..gap.end * stride]
                .as_chunks_mut::<4>()
                .0
            {
                *px = [0x38, 0x22, 0x0f, 255];
            }
        }
        self.origin = origin;
        let mut scaled = 0;
        for i in 0..ph.min(end - origin) as usize {
            let sample = |offset: i64| {
                (((origin + i as i32) as i64 * w + offset).div_euclid(pw) as i32)
                    .clamp(first, last - 1)
            };
            let (y, y2) = (sample(w / 4), sample(3 * w / 4));
            let local = (y - first) as usize;
            let local2 = (y2 - first) as usize;
            let key = Some((y, y2, s.row_version(local), s.row_version(local2)));
            if self.tags[i] == key {
                continue;
            }
            self.tags[i] = key;
            let src = rows.row(local as u32).as_chunks::<4>().0;
            let next = rows.row(local2 as u32).as_chunks::<4>().0;
            let out = &mut dest[i * stride..(i + 1) * stride];
            for (pixel, &(left, right)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&self.samples)
            {
                // Spacing the three channels by 16 bits leaves room for four samples.
                let lanes = |px: [u8; 4]| {
                    let v = u64::from(u32::from_le_bytes(px));
                    (v & 0xff00ff) | ((v & 0xff00) << 24)
                };
                let average =
                    (lanes(src[left]) + lanes(src[right]) + lanes(next[left]) + lanes(next[right]))
                        >> 2;
                *pixel = [
                    average as u8,
                    (average >> 32) as u8,
                    (average >> 16) as u8,
                    255,
                ];
                if pixel[..3] == [1; 3] {
                    pixel[0] = 2;
                }
            }
            scaled += 1;
        }
        scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        history::codec::{Codec, Format},
        scroll::hud::Status,
    };
    use screenz_core::Rect;
    use screenz_stitch::State;
    use std::{fs, path::Path};

    #[test]
    fn panel_stays_clear_of_region_pill_and_screen_edges() {
        for dpi in [96, 120, 144] {
            let screen = Rect::new(-1920, -120, 1920, 1080);
            assert!(Layout::new(screen, screen, dpi).preview.is_none());
            for x in [-1920, -1210, -600] {
                let r = Rect::new(x, 0, 600, 720);
                let layout = Layout::new(r, screen, dpi);
                let p = layout.preview.unwrap();
                let panel = Rect::new(p.x, p.y, p.w as u32, p.h as u32);
                assert!(r.intersect(panel).is_none());
                assert_eq!(screen.intersect(panel), Some(panel));
                let a = layout.pill;
                assert!(
                    Rect::new(a.x, a.y, a.w as u32, a.h as u32)
                        .intersect(panel)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn only_changed_rows_scale_and_undo_refreshes_immediately() -> Result<()> {
        let doc = crate::scroll::tests::synthetic(500, 1600);
        let f = |y| doc.crop(Rect::new(0, y, 500, 450)).unwrap();
        let mut s = Stitcher::new(&f(100)).unwrap();
        let mut panel = Panel::new(Area::new(0, 0, 140, 244), 96)?;
        assert!(panel.scale(&s, false) > 100);
        let original = panel.image.clone();
        assert_eq!(panel.scale(&s, false), 0);
        assert_eq!(s.push(&f(140)), State::Good);
        assert!((9..=12).contains(&panel.scale(&s, false)));
        for y in [270, 460, 590, 740, 920] {
            assert_eq!(s.push(&f(y)), State::Good);
            panel.scale(&s, false);
            let mut fresh = Panel::new(Area::new(0, 0, 140, 244), 96)?;
            fresh.scale(&s, false);
            assert!(fresh.image == panel.image);
        }
        assert!(s.undo());
        panel.scale(&s, true);
        assert!(panel.image == original);
        Ok(())
    }

    #[test]
    #[ignore = "render synthetic controls at three DPIs"]
    fn render_previews() -> Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
        let codec = Codec::new()?;
        for (dpi, suffix) in [(96, "-100"), (120, ""), (144, "-150")] {
            let d = |x| scaled(x, dpi);
            let area = |x, y, w, h| Area::new(d(x), d(y), d(w), d(h));
            let screen = Rect::new(0, 0, d(838) as u32, d(468) as u32);
            let region = Rect::new(d(36), d(32), d(616) as u32, d(334) as u32);
            let layout = Layout::new(region, screen, dpi);
            let mut page = Surface::new(d(616), d(1220))?;
            page.fill(area(0, 0, 616, 1220), 0xfafcfe, 0);
            for (i, (name, title, body, color)) in [
                (
                    "Emma",
                    "Project outline",
                    "The first draft is ready for review.",
                    0x2f6fe4,
                ),
                (
                    "James",
                    "Design notes",
                    "I added examples for each section.",
                    0x0b8082,
                ),
                (
                    "Nora",
                    "Planning",
                    "The team agreed to start on Thursday.",
                    0x705ba7,
                ),
                (
                    "Oliver",
                    "Research",
                    "The interviews are complete.",
                    0xbb6923,
                ),
                (
                    "Emma",
                    "Review",
                    "The notes now include all three studies.",
                    0x2f6fe4,
                ),
                (
                    "Nora",
                    "Schedule",
                    "I moved our review to Thursday afternoon.",
                    0x705ba7,
                ),
                (
                    "James",
                    "Prototypes",
                    "The two layouts are ready.",
                    0x0b8082,
                ),
                (
                    "Oliver",
                    "Feedback",
                    "The short version was easier to read.",
                    0xbb6923,
                ),
                (
                    "Emma",
                    "Next steps",
                    "I will update the layout and send the draft.",
                    0x2f6fe4,
                ),
                (
                    "James",
                    "Design files",
                    "I added the final icons to the project folder.",
                    0x0b8082,
                ),
                (
                    "Nora",
                    "Project review",
                    "We can review the changes together tomorrow.",
                    0x705ba7,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let y = i as i32 * 110;
                page.fill(area(20, y + 19, 36, 36), color, d(18));
                page.text(
                    area(20, y + 19, 36, 36),
                    &name[..1],
                    d(16),
                    0xffffff,
                    650,
                    windows::Win32::Graphics::Gdi::DT_CENTER,
                );
                page.text(
                    area(70, y + 12, 360, 24),
                    name,
                    d(15),
                    0x173453,
                    650,
                    DT_LEFT,
                );
                page.text(
                    area(70, y + 37, 480, 23),
                    title,
                    d(15),
                    0x265577,
                    600,
                    DT_LEFT,
                );
                page.text(
                    area(70, y + 61, 510, 22),
                    body,
                    d(15),
                    0x43596b,
                    400,
                    DT_LEFT,
                );
                page.fill(area(70, y + 100, 520, 1), 0xe0e8f0, 0);
            }
            let doc = page.pixels();
            let s = Stitcher::new(&doc).unwrap();
            let mut out = Surface::new(screen.width as i32, screen.height as i32)?;
            out.fill(area(0, 0, 838, 468), 0xe6eef6, 0);
            let tail = doc.crop(Rect::new(0, d(880), region.width, region.height))?;
            out.image(area(36, 32, 616, 334), &tail);
            for bar in layout.bars {
                out.fill(bar, TEAL, 0);
            }
            layout.paint(
                &mut out,
                layout.pill.x,
                layout.pill.y,
                s.height(),
                Status::Tracking,
            );
            let a = layout.preview.unwrap();
            let mut panel = Panel::new(a, dpi)?;
            panel.scale(&s, false);
            let surface = decorate(a, dpi)?;
            surface.image(panel.viewport, &panel.image);
            surface.mask_rounded(panel.viewport, NAVY, d(6) as f32);
            surface.apply_rounded_alpha(
                Area::new(0, 0, a.w, a.h),
                d(12) as f32,
                Some((TEAL, d(1).max(1) as f32)),
            );
            let pixels = surface.pixels();
            out.composite_premul(a.x, a.y, a.w, a.h, pixels.pixels());
            fs::write(
                dir.join(format!("scroll-preview{suffix}.png")),
                codec.encode(&out.pixels(), Format::Png, false)?,
            )?;
        }
        Ok(())
    }
}
