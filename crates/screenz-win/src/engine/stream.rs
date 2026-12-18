use super::*;
use crate::{DisplayRotation, MessagePump, PumpStatus, d3d11::GpuFence};

/// Exclusive use of an existing duplication session between frozen captures.
pub struct RegionStream<'a> {
    engine: &'a mut CaptureEngine,
    name: String,
    rect: Rect,
    scanout_rect: Rect,
    rotation: DisplayRotation,
    epoch: u64,
    pending: bool,
    fence: Option<GpuFence>,
    marker: Option<u64>,
    last: Bgra8Image,
    seen: bool,
}

fn validate_stream_rect(
    rotation: DisplayRotation,
    bounds: Rect,
    surface_size: (u32, u32),
    rect: Rect,
) -> Result<Rect, WinError> {
    let (sw, sh) = surface_size;
    if !rotation.is_rotated() {
        if rect.is_empty()
            || rect.x < 0
            || rect.y < 0
            || rect.x as u64 + rect.width as u64 > sw as u64
            || rect.y as u64 + rect.height as u64 > sh as u64
        {
            return Err(WinError::InvalidTexture("live region outside display"));
        }
        return Ok(rect);
    }
    let desktop_size = (bounds.width, bounds.height);
    if rotation.unrotated_dimensions(desktop_size.0, desktop_size.1) != (sw, sh) {
        return Err(WinError::InvalidTexture(
            "live region display geometry mismatch",
        ));
    }
    rotation
        .to_scanout_rect(rect, desktop_size)
        .ok_or(WinError::InvalidTexture("live region outside display"))
}

impl CaptureEngine {
    pub fn stream_region(&mut self, name: &str, rect: Rect) -> Result<RegionStream<'_>, WinError> {
        let (device, session, _) = self.core.stream_parts(name)?;
        let rotation = session.rotation();
        let scanout_rect =
            validate_stream_rect(rotation, session.bounds(), session.surface_size(), rect)?;
        let fence = device.try_create_fence();
        Ok(RegionStream {
            fence,
            marker: None,
            epoch: self.system_events_seen(),
            engine: self,
            name: name.to_owned(),
            rect,
            scanout_rect,
            rotation,
            pending: false,
            last: Bgra8Image::new_zeroed(rect.width, rect.height)?,
            seen: false,
        })
    }
}
impl RegionStream<'_> {
    pub fn step(&mut self, pump: &mut MessagePump, wait: Duration) -> Result<PumpStatus, WinError> {
        let wake = self
            .fence
            .as_ref()
            .zip(self.marker)
            .and_then(|(f, v)| (f.completed_value() < v).then(|| f.event_handle()));
        let wait = if self.pending && wake.is_none() {
            wait.min(Duration::from_micros(400))
        } else {
            wait
        };
        let status = pump.step_with_event(self.engine, wait, wake)?;
        if self.engine.system_events_seen() != self.epoch {
            return Err(WinError::AccessLost);
        }
        Ok(status)
    }
    /// The last complete CPU view remains valid while a later GPU read is pending.
    pub fn latest(&self) -> Option<&Bgra8Image> {
        self.seen.then_some(&self.last)
    }
    pub fn pending(&self) -> bool {
        self.pending
    }
    pub fn poll(&mut self) -> Result<Option<&Bgra8Image>, WinError> {
        let (device, session, staging) = self.engine.core.stream_parts(&self.name)?;
        if !self.pending {
            let frame = match session.acquire_next_frame(0) {
                Ok(f) => f,
                Err(WinError::Timeout) => return Ok(None),
                Err(e) => return Err(e),
            };
            if !frame.info().has_desktop_image() || !frame.touches(self.scanout_rect) {
                return Ok(None);
            }
            device.queue_region(frame.texture(), staging, self.scanout_rect)?;
            self.marker = self.fence.as_ref().and_then(|f| f.signal_and_arm().ok());
            device.flush();
            self.pending = true;
        }
        let Some(view) = device.map_region(staging, self.scanout_rect)? else {
            return Ok(None);
        };
        self.pending = false;
        self.marker = None;
        let changed = if self.rotation.is_rotated() {
            self.rotation.rotate_region_into(
                |sy| view.row(sy),
                self.scanout_rect.width,
                self.scanout_rect.height,
                &mut self.last,
                !self.seen,
            )
        } else {
            let mut changed = !self.seen;
            for (y, row) in self
                .last
                .pixels_mut()
                .chunks_exact_mut(self.rect.width as usize * 4)
                .enumerate()
            {
                let src = view.row(y as u32);
                changed = update_row(row, src, changed);
            }
            changed
        };
        self.seen = true;
        Ok(changed.then_some(&self.last))
    }
}
impl Drop for RegionStream<'_> {
    fn drop(&mut self) {
        // An update from after the last region read can reseed the existing desktop cache.
        if self.epoch != self.engine.system_events_seen()
            || !self
                .engine
                .prewarm(&self.name)
                .is_ok_and(|s| s.desktop_updates != 0 && s.has_valid_image)
        {
            let _ = self.engine.invalidate_session(&self.name);
        }
    }
}

fn update_row(row: &mut [u8], src: &[u8], changed: bool) -> bool {
    if changed {
        row.copy_from_slice(src);
        return true;
    }
    let mut at = 0;
    while at + 64 <= row.len() {
        let block: [u8; 64] = src[at..at + 64].try_into().unwrap();
        if row[at..at + 64] != block {
            row[at..at + 64].copy_from_slice(&block);
            row[at + 64..].copy_from_slice(&src[at + 64..]);
            return true;
        }
        at += 64;
    }
    let mut dirty = false;
    for (out, &input) in row[at..].iter_mut().zip(&src[at..]) {
        dirty |= *out != input;
        *out = input;
    }
    dirty
}

#[test]
fn changed_row_copies_tail_and_skips_later_comparisons() {
    for index in [0, 15, 63, 64, 128, 130] {
        let mut row = [0u8; 131];
        let mut input = row;
        input[index] = 1;
        assert!(update_row(&mut row, &input, false));
        assert_eq!(row, input);
        assert!(!update_row(&mut row, &input, false));
        assert!(update_row(&mut row, &input, true));
    }
}

#[test]
fn unrotated_stream_allows_transient_bounds_surface_difference() {
    let rect = Rect::new(10, 20, 300, 400);
    // Unrotated display: transient mismatch between bounds and surface_size still succeeds when
    // rect fits inside surface_size.
    let got = validate_stream_rect(
        DisplayRotation::Identity,
        Rect::new(0, 0, 1920, 1080),
        (2560, 1440),
        rect,
    )
    .unwrap();
    assert_eq!(got, rect);
    assert!(
        validate_stream_rect(
            DisplayRotation::Identity,
            Rect::new(0, 0, 2560, 1440),
            (1920, 1080),
            Rect::new(0, 0, 2000, 500),
        )
        .is_err()
    );
    // Rotated display maps desktop rect into scanout coordinates and requires matching geometry.
    let rot_scan = validate_stream_rect(
        DisplayRotation::Rotate90,
        Rect::new(0, 0, 1080, 1920),
        (1920, 1080),
        rect,
    )
    .unwrap();
    assert_eq!(rot_scan, Rect::new(20, 1080 - 310, 400, 300));
    assert!(
        validate_stream_rect(
            DisplayRotation::Rotate90,
            Rect::new(0, 0, 1080, 1920),
            (2560, 1440),
            rect,
        )
        .is_err()
    );
}
