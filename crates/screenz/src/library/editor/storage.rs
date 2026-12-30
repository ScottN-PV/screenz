use super::*;
use crate::history::codec::{Codec, Format};
use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

pub(super) fn hash(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}
const MAGIC: &[u8] = b"SZM\x01";
fn encode(key: Key, doc: &Doc, thumb: u64) -> Result<Vec<u8>> {
    if !doc.valid(bounds(key)) {
        return Err("invalid edit bounds or size".into());
    }
    let mut bytes = MAGIC.to_vec();
    for n in [key.ticks, thumb] {
        bytes.extend(n.to_le_bytes());
    }
    for n in [key.width, key.height, doc.0.len() as u32] {
        bytes.extend(n.to_le_bytes());
    }
    for m in &doc.0 {
        bytes.extend([m.tool as u8, m.style.color, m.style.width]);
        for n in [m.a.0, m.a.1, m.b.0, m.b.1, m.text.len() as i32] {
            bytes.extend(n.to_le_bytes());
        }
        bytes.extend(m.text.as_bytes());
    }
    bytes.extend(hash(&bytes).to_le_bytes());
    Ok(bytes)
}
fn decode(key: Key, bytes: &[u8]) -> Option<Loaded> {
    fn get<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
        b.split_off(..N)?.try_into().ok()
    }
    let (data, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    if hash(data).to_le_bytes() != sum {
        return None;
    }
    let mut b = data.strip_prefix(MAGIC)?;
    if u64::from_le_bytes(get(&mut b)?) != key.ticks {
        return None;
    }
    let thumbnail = Some(u64::from_le_bytes(get(&mut b)?));
    if (
        u32::from_le_bytes(get(&mut b)?),
        u32::from_le_bytes(get(&mut b)?),
    ) != (key.width, key.height)
    {
        return None;
    }
    let count = u32::from_le_bytes(get(&mut b)?);
    if count > 256 {
        return None;
    }
    let mut doc = Doc::default();
    for _ in 0..count {
        let [kind, color, width] = get(&mut b)?;
        let mut n = || Some(i32::from_le_bytes(get(&mut b)?));
        let mut m = Mark::new(
            *TOOLS.get(kind as usize)?,
            (n()?, n()?),
            (n()?, n()?),
            Style { color, width },
        );
        let len = usize::try_from(n()?).ok()?;
        m.text = std::str::from_utf8(b.split_off(..len)?).ok()?.into();
        doc.0.push(m);
    }
    (b.is_empty() && doc.valid(bounds(key))).then_some(Loaded {
        doc,
        thumbnail,
        damaged: false,
    })
}
pub fn load(folder: &Folder, key: Key) -> Loaded {
    match folder.read_marks(key) {
        Ok(None) => return Loaded::default(),
        Ok(Some(bytes)) => {
            if let Some(data) = decode(key, &bytes) {
                return data;
            }
        }
        Err(_) => {}
    }
    crate::log::recovered("History: unreadable or unsupported marks. Original shown.".into());
    Loaded {
        damaged: true,
        ..Default::default()
    }
}
#[cfg(test)]
pub fn encode_marks(key: Key, doc: &Doc, thumb: u64) -> Result<Vec<u8>> {
    encode(key, doc, thumb)
}
pub fn decode_validated(key: Key, bytes: &[u8]) -> Option<Loaded> {
    decode(key, bytes)
}
pub fn with_edit_write_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = EDIT_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    f()
}
// The save worker, preview decoder, and flat-file rename gate serialize the revision
// check with the commit, never with image decoding or rendering.
static EDIT_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn cache_preview(
    folder: &Folder,
    key: Key,
    data: &Loaded,
    thumb: &[u8],
) -> Result<Option<Vec<u8>>> {
    if data.damaged || data.thumbnail.is_none() || data.doc.0.is_empty() {
        return Ok(None);
    }
    let bytes = encode(key, &data.doc, hash(thumb))?;
    let _guard = EDIT_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if folder.has_permanent_pending(key.ticks) {
        return Ok(None);
    }
    let Some(current) = folder.read_marks(key)? else {
        return Ok(None);
    };
    if decode(key, &current).is_some_and(|d| d.doc == data.doc && d.thumbnail == data.thumbnail) {
        folder.write_edits(key, &bytes, Some(thumb))?;
        return Ok(Some(bytes));
    }
    Ok(None)
}
#[cfg(test)]
pub fn save(folder: &Folder, key: Key, doc: &Doc, image: Option<&Bgra8Image>) -> Result<()> {
    let _ = save_returning_marks(folder, key, doc, image)?;
    Ok(())
}
pub fn save_returning_marks(
    folder: &Folder,
    key: Key,
    doc: &Doc,
    image: Option<&Bgra8Image>,
) -> Result<Option<Vec<u8>>> {
    if !doc.valid(bounds(key)) {
        return Err("invalid edit".into());
    }
    let thumb = if let Some(image) = image {
        let render = render::Render::new(image, doc)?;
        Some(Codec::with_mode(COINIT_APARTMENTTHREADED)?.encode(
            &render.thumbnail()?,
            Format::Png,
            false,
        )?)
    } else {
        None
    };
    if doc.0.is_empty() {
        for wait in [10, 25, 50, 0] {
            match commit_clear(folder, key, thumb.as_deref()) {
                Err(err) if wait != 0 && busy(err.as_ref()) => {
                    std::thread::sleep(std::time::Duration::from_millis(wait));
                }
                Ok(()) => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        unreachable!()
    }
    let bytes = encode(key, doc, thumb.as_deref().map_or(0, hash))?;
    for wait in [10, 25, 50, 0] {
        match commit(folder, key, &bytes, thumb.as_deref()) {
            Err(err) if wait != 0 && busy(err.as_ref()) => {
                std::thread::sleep(std::time::Duration::from_millis(wait));
            }
            Ok(()) => return Ok(Some(bytes)),
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}
fn busy(err: &(dyn std::error::Error + 'static)) -> bool {
    let code = err
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        .or_else(|| {
            err.downcast_ref::<windows::core::Error>()
                .map(|e| e.code().0 & 0xffff)
        });
    matches!(code, Some(5 | 32 | 33))
}
fn commit(folder: &Folder, key: Key, bytes: &[u8], thumb: Option<&[u8]>) -> Result<()> {
    let _guard = EDIT_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if folder.has_permanent_pending(key.ticks) {
        return Err("permanent edit in progress".into());
    }
    if let Some(previous) = folder.read_marks(key)?
        && decode(key, &previous).is_none()
    {
        return Err("unsupported marks file".into());
    }
    folder.write_edits(key, bytes, thumb)
}
fn commit_clear(folder: &Folder, key: Key, thumb: Option<&[u8]>) -> Result<()> {
    let _guard = EDIT_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if folder.has_permanent_pending(key.ticks) {
        return Err("permanent edit in progress".into());
    }
    if let Some(previous) = folder.read_marks(key)?
        && decode(key, &previous).is_none()
    {
        return Err("unsupported marks file".into());
    }
    folder.clear_edits(key, thumb)
}
impl Loaded {
    pub fn matches_thumbnail(&self, bytes: &[u8]) -> bool {
        !self.damaged && self.thumbnail.is_none_or(|h| h == hash(bytes))
    }
}
#[test]
fn sidecar_rejects_corruption_unknown_versions_and_wrong_original() {
    let key = Key {
        ticks: 133000000000000000,
        width: 500,
        height: 300,
    };
    let mut m = Mark::new(Tool::Text, (5, 6), (145, 70), Style::default_for(key));
    m.text = "First\n第二".into();
    let doc = Doc(vec![m]);
    let mut b = encode(key, &doc, 1234).unwrap();
    assert_eq!(decode(key, &b).unwrap().doc, doc);
    assert!(
        decode(
            Key {
                ticks: key.ticks + 1,
                ..key
            },
            &b
        )
        .is_none()
    );
    for n in 0..b.len() {
        assert!(decode(key, &b[..n]).is_none());
        b[n] ^= 1;
        assert!(decode(key, &b).is_none());
        b[n] ^= 1;
    }
    b[3] = 99;
    b.truncate(b.len() - 8);
    b.extend(hash(&b).to_le_bytes());
    assert!(decode(key, &b).is_none());
    let d = crate::history::files::Temp::new();
    let f = Folder::open(&d.0).unwrap();
    std::fs::write(f.path(key, false), b"original").unwrap();
    save(&f, key, &doc, None).unwrap();
    assert_eq!(load(&f, key).doc, doc);
    std::fs::write(f.marks_path(key), &b).unwrap();
    assert!(save(&f, key, &Doc::default(), None).is_err());
    assert_eq!(f.read_marks(key).unwrap().unwrap(), b);
    assert_eq!(f.read(key, false).unwrap(), b"original");
}
