use super::*;
use std::{
    fs::File,
    io::{Seek, SeekFrom, Write},
    sync::{Arc, Mutex},
};
use windows::{
    Win32::Foundation::{E_FAIL, E_NOTIMPL, E_POINTER, S_OK},
    core::{HRESULT, Ref, Result as ComResult},
};

enum Sink {
    File(File),
    Session(Arc<Mutex<std::io::Cursor<Vec<u8>>>>),
}
#[windows::core::implement(IStream)]
struct Output(Sink);

#[allow(non_snake_case)]
impl ISequentialStream_Impl for Output_Impl {
    fn Read(&self, _: *mut core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
    fn Write(&self, src: *const core::ffi::c_void, len: u32, written: *mut u32) -> HRESULT {
        if src.is_null() && len != 0 {
            return E_POINTER;
        }
        // COM supplies len readable bytes and an optional count pointer.
        if !written.is_null() {
            unsafe { written.write(0) }
        }
        if len != 0 {
            let bytes = unsafe { std::slice::from_raw_parts(src.cast::<u8>(), len as usize) };
            let result = match &self.0 {
                Sink::File(f) => {
                    let mut file = f;
                    file.write_all(bytes)
                }
                Sink::Session(data) => {
                    let mut out = data.lock().unwrap();
                    if out.position().saturating_add(u64::from(len))
                        > screenz_stitch::MAX_BYTES as u64
                    {
                        return E_FAIL;
                    }
                    out.write_all(bytes)
                }
            };
            if result.is_err() {
                return E_FAIL;
            }
        }
        if !written.is_null() {
            unsafe { written.write(len) }
        }
        S_OK
    }
}
#[allow(non_snake_case)]
impl IStream_Impl for Output_Impl {
    fn Seek(&self, offset: i64, base: STREAM_SEEK, pos: *mut u64) -> ComResult<()> {
        let origin = match base {
            STREAM_SEEK_SET if offset >= 0 => SeekFrom::Start(offset as u64),
            STREAM_SEEK_CUR => SeekFrom::Current(offset),
            STREAM_SEEK_END => SeekFrom::End(offset),
            _ => return Err(E_FAIL.into()),
        };
        let value = match &self.0 {
            Sink::File(f) => {
                let mut file = f;
                file.seek(origin)
            }
            Sink::Session(data) => data.lock().unwrap().seek(origin),
        }
        .map_err(|_| E_FAIL)?;
        if !pos.is_null() {
            unsafe { pos.write(value) }
        }
        Ok(())
    }
    fn SetSize(&self, len: u64) -> ComResult<()> {
        match &self.0 {
            Sink::File(f) => f.set_len(len).map_err(|_| E_FAIL.into()),
            Sink::Session(data) => {
                let n = usize::try_from(len).map_err(|_| E_FAIL)?;
                if n > screenz_stitch::MAX_BYTES {
                    return Err(E_FAIL.into());
                }
                data.lock().unwrap().get_mut().resize(n, 0);
                Ok(())
            }
        }
    }
    fn Commit(&self, _: &STGC) -> ComResult<()> {
        Ok(())
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn Revert(&self) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn Stat(&self, _: *mut STATSTG, _: &STATFLAG) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }
    fn Clone(&self) -> ComResult<IStream> {
        Err(E_NOTIMPL.into())
    }
}

impl Codec {
    fn strip_encoder(
        &self,
        file: &File,
        w: usize,
        h: usize,
        format: Format,
    ) -> Result<(IWICBitmapEncoder, IWICBitmapFrameEncode)> {
        self.encoder(Output(Sink::File(file.try_clone()?)).into(), w, h, format)
    }
    fn encoder(
        &self,
        stream: IStream,
        w: usize,
        h: usize,
        format: Format,
    ) -> Result<(IWICBitmapEncoder, IWICBitmapFrameEncode)> {
        let container = match format {
            Format::Png => GUID_ContainerFormatPng,
            Format::Jpg => GUID_ContainerFormatJpeg,
            Format::Bmp => GUID_ContainerFormatBmp,
        };

        let (encoder, frame) = unsafe {
            let encoder = self.factory.CreateEncoder(&container, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let frame = frame.ok_or("missing frame")?;
            if format == Format::Jpg {
                let prop = PROPBAG2 {
                    pstrName: windows::core::PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
                    ..Default::default()
                };
                let value = VARIANT::from(0.92f32);
                options
                    .as_ref()
                    .ok_or("missing JPG options")?
                    .Write(1, &prop, &value)?;
            }
            frame.Initialize(options.as_ref())?;
            frame.SetSize(w as u32, h as u32)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            if format != GUID_WICPixelFormat24bppBGR {
                return Err("unsupported output format".into());
            }
            (encoder, frame)
        };
        Ok((encoder, frame))
    }
    fn scroll_stream(
        &self,
        stream: IStream,
        rows: &screenz_stitch::Rows,
        format: Format,
    ) -> Result<()> {
        let w = rows.width() as usize;
        let (encoder, frame) = self.encoder(stream, w, rows.height(), format)?;
        let mut buf = vec![0; w * 3 * 32];
        for y in (0..rows.height()).step_by(32) {
            let n = (rows.height() - y).min(32);
            let data = &mut buf[..n * w * 3];
            for (i, line) in data.chunks_exact_mut(w * 3).enumerate() {
                for (src, dst) in rows
                    .row((y + i) as u32)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(line.as_chunks_mut::<3>().0)
                {
                    dst.copy_from_slice(&src[..3]);
                }
            }
            unsafe { frame.WritePixels(n as u32, (3 * w) as u32, data)? };
        }
        unsafe {
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
    pub fn export_scroll(
        &self,
        file: &File,
        rows: &screenz_stitch::Rows,
        format: Format,
    ) -> Result<()> {
        self.scroll_stream(Output(Sink::File(file.try_clone()?)).into(), rows, format)
    }
    pub fn session_png(&self, rows: &screenz_stitch::Rows) -> Result<Vec<u8>> {
        let data = Arc::default();
        self.scroll_stream(
            Output(Sink::Session(Arc::clone(&data))).into(),
            rows,
            Format::Png,
        )?;
        Ok(std::mem::take(data.lock().unwrap().get_mut()))
    }
    pub fn write_edit(
        &self,
        file: &File,
        format: Format,
        render: &crate::library::editor::render::Render<'_>,
    ) -> Result<()> {
        let w = render.region.w as usize;
        let h = render.region.h as usize;
        let (encoder, frame) = self.strip_encoder(file, w, h, format)?;
        let mut row = vec![0; 4 * w];
        let mut strip = vec![0; 3 * w * 32];
        for y in (0..h).step_by(32) {
            let count = (h - y).min(32);
            let data = &mut strip[..3 * w * count];
            for (i, r) in data.chunks_exact_mut(3 * w).enumerate() {
                render.row((y + i) as u32, &mut row);
                for (src, dst) in row.as_chunks::<4>().0.iter().zip(r.as_chunks_mut::<3>().0) {
                    dst.copy_from_slice(&src[..3]);
                }
            }
            unsafe {
                frame.WritePixels(count as u32, (3 * w) as u32, data)?;
            }
        }
        unsafe {
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
    pub fn write_blocks(&self, file: &File, rows: impl Blocks) -> Result<Bgra8Image> {
        let (w, h) = (rows.borrow().width() as usize, rows.borrow().height());
        let scale = (480. / w as f64).min(288. / h as f64).min(1.);
        let (tw, th) = (
            (w as f64 * scale).round().max(1.) as usize,
            (h as f64 * scale).round().max(1.) as usize,
        );
        let mut sums = vec![[0u64; 4]; tw * th];
        let columns: Vec<_> = (0..w).map(|x| x * tw / w).collect();
        let (encoder, frame) = self.strip_encoder(file, w, h, Format::Png)?;
        let mut y = 0;
        let mut strip = Vec::new();
        rows.encode_blocks(|block| -> Result<()> {
            strip.resize(block.len() / 4 * 3, 0);
            for (src, dst) in block.chunks_exact(4 * w).zip(strip.chunks_exact_mut(3 * w)) {
                let start = y * th / h * tw;
                for ((px, out), &x) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<3>().0)
                    .zip(&columns)
                {
                    out.copy_from_slice(&px[..3]);
                    let sum = &mut sums[start + x];
                    for c in 0..3 {
                        sum[c] += u64::from(px[c]);
                    }
                    sum[3] += 1;
                }
                y += 1;
            }
            unsafe {
                frame.WritePixels((block.len() / (4 * w)) as u32, (3 * w) as u32, &strip)?;
            }
            Ok(())
        })?;
        unsafe {
            frame.Commit()?;
            encoder.Commit()?;
        }
        let mut small = Bgra8Image::new_zeroed(tw as u32, th as u32)?;
        for (px, [b, g, r, n]) in small
            .pixels_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(sums)
        {
            *px = [(b / n) as u8, (g / n) as u8, (r / n) as u8, 255];
        }
        Ok(small)
    }
}
