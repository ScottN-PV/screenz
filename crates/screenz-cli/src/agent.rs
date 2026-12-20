use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

use crate::{history, json};

pub const AGENT_MAX_ITEMS: usize = 200;
pub const AGENT_MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const AGENT_TTL_TICKS: u64 = 24 * 3600 * 10_000_000;
const MAX_AGENT_WIDTH: u32 = 16_384;
const MAX_AGENT_HEIGHT: u32 = 60_000;

#[derive(Clone, Debug, PartialEq)]
pub struct AgentMeta {
    pub id: String,
    pub origin: Option<[i32; 2]>,
    pub width: u32,
    pub height: u32,
    pub scale: Option<f64>,
    pub source: String,
    pub time: String,
    pub expires: String,
    pub source_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentEntry {
    pub meta: AgentMeta,
    pub path: PathBuf,
    pub sidecar_path: PathBuf,
    pub ticks: u64,
    pub expires_ticks: u64,
    pub total_bytes: u64,
}

#[derive(Debug)]
pub enum AgentLookupError {
    MissingOrExpired(String),
    Runtime(String),
}

pub fn agent_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable is missing.".to_string())?;
    Ok(PathBuf::from(local)
        .join(history::IDENTITY_NAME)
        .join("agent"))
}

/// Parses Screenz's exact canonical Agent Store stem: `agent-<18 digits>-<w>x<h>`.
/// Only files matching this exact pattern are ever managed or pruned by the Agent Store.
pub fn parse_canonical_agent_id(id: &str) -> Option<(u64, u32, u32)> {
    let rest = id.strip_prefix("agent-")?;
    let (stamp, dims) = rest.split_once('-')?;
    if stamp.len() != 18 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (w_str, h_str) = dims.split_once('x')?;
    let ticks: u64 = stamp.parse().ok()?;
    let width: u32 = w_str.parse().ok()?;
    let height: u32 = h_str.parse().ok()?;
    if width == 0 || height == 0 || width > MAX_AGENT_WIDTH || height > MAX_AGENT_HEIGHT {
        return None;
    }
    let canonical = format_agent_id(ticks, width, height);
    (id == canonical).then_some((ticks, width, height))
}

pub fn is_canonical_agent_id(id: &str) -> bool {
    parse_canonical_agent_id(id).is_some()
}

fn format_agent_id(ticks: u64, width: u32, height: u32) -> String {
    format!("agent-{ticks:018}-{width}x{height}")
}

/// Parses an interrupted Agent Store `.part` filename created by `next_part_path`:
/// `<canonical_id>.(png|json).<pid>.<seq>.part`, returning the embedded timestamp ticks.
fn parse_agent_part_ticks(name: &str) -> Option<u64> {
    let without_part = name.strip_suffix(".part")?;
    let (prefix, seq) = without_part.rsplit_once('.')?;
    if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (base, pid) = prefix.rsplit_once('.')?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let stem = base
        .strip_suffix(".png")
        .or_else(|| base.strip_suffix(".json"))?;
    let (ticks, _, _) = parse_canonical_agent_id(stem)?;
    Some(ticks)
}

impl AgentMeta {
    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"id\":{},\"origin\":{},\"width\":{},\"height\":{},\"scale\":{},\"source\":{},\"time\":{},\"expires\":{}",
            json::escape(&self.id),
            json::format_origin(self.origin),
            self.width,
            self.height,
            json::format_scale(self.scale),
            json::escape(&self.source),
            json::escape(&self.time),
            json::escape(&self.expires),
        );
        if let Some(src_id) = &self.source_id {
            s.push_str(&format!(",\"source_id\":{}", json::escape(src_id)));
        }
        s.push('}');
        s
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        let val = json::parse(raw)?;
        let obj = val
            .as_object()
            .ok_or_else(|| "Agent sidecar must be a JSON object.".to_string())?;
        let id = obj
            .get("id")
            .and_then(json::Value::as_str)
            .filter(|s| is_canonical_agent_id(s))
            .ok_or_else(|| "Agent sidecar missing valid id.".to_string())?
            .to_string();
        let width = obj
            .get("width")
            .and_then(json::Value::as_u32)
            .filter(|&w| w > 0)
            .ok_or_else(|| "Agent sidecar missing valid width.".to_string())?;
        let height = obj
            .get("height")
            .and_then(json::Value::as_u32)
            .filter(|&h| h > 0)
            .ok_or_else(|| "Agent sidecar missing valid height.".to_string())?;
        let scale = match obj.get("scale") {
            Some(json::Value::Null) | None => None,
            Some(v) => Some(
                v.as_f64()
                    .ok_or_else(|| "Agent sidecar has invalid scale.".to_string())?,
            ),
        };
        let origin = match obj.get("origin") {
            Some(json::Value::Null) | None => None,
            Some(v) => {
                let arr = v
                    .as_array()
                    .filter(|a| a.len() == 2)
                    .ok_or_else(|| "Agent sidecar has invalid origin.".to_string())?;
                let x = arr[0]
                    .as_i32()
                    .ok_or_else(|| "Agent sidecar has invalid origin x.".to_string())?;
                let y = arr[1]
                    .as_i32()
                    .ok_or_else(|| "Agent sidecar has invalid origin y.".to_string())?;
                Some([x, y])
            }
        };
        let source = obj
            .get("source")
            .and_then(json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let time = obj
            .get("time")
            .and_then(json::Value::as_str)
            .ok_or_else(|| "Agent sidecar missing time.".to_string())?
            .to_string();
        let expires = obj
            .get("expires")
            .and_then(json::Value::as_str)
            .ok_or_else(|| "Agent sidecar missing expires.".to_string())?
            .to_string();
        let source_id = match obj.get("source_id") {
            Some(json::Value::Null) | None => None,
            Some(v) => {
                let s = v
                    .as_str()
                    .filter(|s| is_canonical_agent_id(s))
                    .ok_or_else(|| "Agent sidecar has invalid source_id.".to_string())?;
                Some(s.to_string())
            }
        };
        Ok(Self {
            id,
            origin,
            width,
            height,
            scale,
            source,
            time,
            expires,
            source_id,
        })
    }
}

pub fn remove_item_files(dir: &Path, id: &str) {
    if !is_canonical_agent_id(id) {
        return;
    }
    let _ = fs::remove_file(dir.join(format!("{id}.png")));
    let _ = fs::remove_file(dir.join(format!("{id}.json")));
}

fn verify_plain_dir_or_missing(dir: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!(
            "Cannot access Agent Store folder '{}': {e}",
            dir.display()
        )),
        Ok(meta) => {
            if !meta.is_dir() || !history::is_plain(&meta) {
                Err(format!(
                    "Agent Store folder '{}' is a reparse point or not a directory.",
                    dir.display()
                ))
            } else {
                Ok(true)
            }
        }
    }
}

/// Strictly read-only scan of valid canonical Agent Store items. Never modifies or deletes files.
fn scan_raw_readonly(dir: &Path) -> Result<Vec<AgentEntry>, String> {
    if !verify_plain_dir_or_missing(dir)? {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    let iter = fs::read_dir(dir)
        .map_err(|e| format!("Cannot read Agent Store folder '{}': {e}", dir.display()))?;
    for item in iter {
        let item = item.map_err(|e| format!("Cannot read Agent Store entry: {e}"))?;
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(id) = name_str.strip_suffix(".json") else {
            continue;
        };
        let Some((id_ticks, _, _)) = parse_canonical_agent_id(id) else {
            continue;
        };
        let Ok(json_meta) = item.metadata() else {
            continue;
        };
        if !history::is_regular(&json_meta) || json_meta.len() > 64 * 1024 {
            continue;
        }
        let sidecar_path = dir.join(name_str);
        let png_path = dir.join(format!("{id}.png"));
        let Ok(png_meta) = fs::symlink_metadata(&png_path) else {
            continue;
        };
        if !history::is_regular(&png_meta) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&sidecar_path) else {
            continue;
        };
        let Ok(meta) = AgentMeta::from_json(&raw) else {
            continue;
        };
        if meta.id != id {
            continue;
        }
        let expires_ticks = history::parse_utc(&meta.expires)
            .unwrap_or_else(|| id_ticks.saturating_add(AGENT_TTL_TICKS));
        entries.push(AgentEntry {
            meta,
            path: png_path,
            sidecar_path,
            ticks: id_ticks,
            expires_ticks,
            total_bytes: png_meta.len().saturating_add(json_meta.len()),
        });
    }
    entries.sort_unstable_by(|a, b| {
        b.ticks
            .cmp(&a.ticks)
            .then_with(|| b.meta.id.cmp(&a.meta.id))
    });
    Ok(entries)
}

fn is_stale_by_age(embedded_ticks: u64, meta: &fs::Metadata, now_ticks: u64) -> bool {
    let mtime = meta.last_write_time();
    now_ticks >= embedded_ticks.saturating_add(AGENT_TTL_TICKS)
        || (mtime > 0 && now_ticks >= mtime.saturating_add(AGENT_TTL_TICKS))
}

/// Prunes expired items, corrupt/orphan canonical sidecars, orphan canonical PNGs, and stale
/// `.part` files inside `dir`, and enforces item-count and byte-size caps while protecting any ID
/// listed in `protected_ids`. Never touches files outside Screenz's canonical Agent Store naming.
pub fn prune_and_scan_protected_at(
    dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    protected_ids: &[&str],
) -> Result<Vec<AgentEntry>, String> {
    if !verify_plain_dir_or_missing(dir)? {
        return Ok(Vec::new());
    }
    let entries = scan_raw_readonly(dir)?;
    let mut valid_ids = std::collections::HashSet::with_capacity(entries.len());
    for e in &entries {
        valid_ids.insert(e.meta.id.clone());
    }

    // Reserve capacity for protected entries first so they are never evicted during a command's batch.
    let mut protected_count = 0usize;
    let mut protected_bytes = 0u64;
    for entry in &entries {
        if protected_ids.contains(&entry.meta.id.as_str()) {
            protected_count += 1;
            protected_bytes = protected_bytes.saturating_add(entry.total_bytes);
        }
    }

    let mut kept = Vec::with_capacity(entries.len());
    let mut non_protected_count = 0usize;
    let mut non_protected_bytes = 0u64;

    for entry in entries {
        let is_protected = protected_ids.contains(&entry.meta.id.as_str());
        if is_protected {
            kept.push(entry);
            continue;
        }
        let expired = now_ticks >= entry.expires_ticks;
        let next_count = protected_count + non_protected_count + 1;
        let next_bytes = protected_bytes
            .saturating_add(non_protected_bytes)
            .saturating_add(entry.total_bytes);
        let over_count = next_count > max_items;
        let over_bytes = (protected_count + non_protected_count) > 0 && next_bytes > max_bytes;
        if expired || over_count || over_bytes {
            remove_item_files(dir, &entry.meta.id);
        } else {
            non_protected_count += 1;
            non_protected_bytes = non_protected_bytes.saturating_add(entry.total_bytes);
            kept.push(entry);
        }
    }

    // Clean stale corrupt/orphan canonical sidecars, orphan canonical PNGs, and interrupted `.part`
    // files past the 24-hour TTL. Never touches unrelated filenames.
    if let Ok(iter) = fs::read_dir(dir) {
        for item in iter.flatten() {
            let name = item.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !history::is_regular(&meta) {
                continue;
            }
            if let Some(part_ticks) = parse_agent_part_ticks(name_str) {
                if is_stale_by_age(part_ticks, &meta, now_ticks) {
                    let _ = fs::remove_file(dir.join(name_str));
                }
                continue;
            }
            if let Some(id) = name_str
                .strip_suffix(".json")
                .or_else(|| name_str.strip_suffix(".png"))
                && let Some((ticks, _, _)) = parse_canonical_agent_id(id)
                && !valid_ids.contains(id)
                && !protected_ids.contains(&id)
                && is_stale_by_age(ticks, &meta, now_ticks)
            {
                let _ = fs::remove_file(dir.join(name_str));
            }
        }
    }

    Ok(kept)
}

pub fn prune_and_scan_at(
    dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
) -> Result<Vec<AgentEntry>, String> {
    prune_and_scan_protected_at(dir, now_ticks, max_items, max_bytes, &[])
}

pub fn scan_agent_store(dir: &Path) -> Result<Vec<AgentEntry>, String> {
    prune_and_scan_at(dir, history::utc_now(), AGENT_MAX_ITEMS, AGENT_MAX_BYTES)
}

pub struct WriteParams<'a> {
    pub width: u32,
    pub height: u32,
    pub scale: Option<f64>,
    pub origin: Option<[i32; 2]>,
    pub source: &'a str,
    pub source_id: Option<&'a str>,
    pub png_bytes: &'a [u8],
}

/// Computes the exact serialized JSON sidecar byte length for an Agent Store write so callers
/// can account for PNG + sidecar bytes together before writing a batch.
pub fn sidecar_json_len(now_ticks: u64, params: &WriteParams<'_>) -> u64 {
    let meta = AgentMeta {
        id: format_agent_id(now_ticks, params.width, params.height),
        origin: params.origin,
        width: params.width,
        height: params.height,
        scale: params.scale,
        source: params.source.to_string(),
        time: history::format_utc(now_ticks),
        expires: history::format_utc(now_ticks.saturating_add(AGENT_TTL_TICKS)),
        source_id: params.source_id.map(str::to_string),
    };
    meta.to_json().len() as u64
}

pub fn write_agent_item_at(
    dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    params: &WriteParams<'_>,
) -> Result<AgentEntry, String> {
    write_agent_item_protected_at(dir, now_ticks, max_items, max_bytes, &[], params)
}

pub fn write_agent_item_protected_at(
    dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    protected_ids: &[&str],
    params: &WriteParams<'_>,
) -> Result<AgentEntry, String> {
    let _guard = history::ensure_safe_dir(dir)?;
    let mut ticks = now_ticks;
    if let Ok(existing) = scan_raw_readonly(dir)
        && let Some(newest) = existing.first()
    {
        ticks = ticks.max(newest.ticks.saturating_add(1));
    }
    let expires_ticks = now_ticks.saturating_add(AGENT_TTL_TICKS);
    let time_str = history::format_utc(now_ticks);
    let expires_str = history::format_utc(expires_ticks);

    for _ in 0..256 {
        let id = format_agent_id(ticks, params.width, params.height);
        if !is_canonical_agent_id(&id) {
            return Err("Capture dimensions exceed Agent Store limits.".into());
        }
        let png_name = format!("{id}.png");
        let json_name = format!("{id}.json");
        let png_dest = dir.join(&png_name);
        let json_dest = dir.join(&json_name);

        let png_temp = history::next_part_path(dir, &png_name);
        match history::atomic_write_file(&png_temp, &png_dest, params.png_bytes, false) {
            Ok(()) => {
                let meta = AgentMeta {
                    id: id.clone(),
                    origin: params.origin,
                    width: params.width,
                    height: params.height,
                    scale: params.scale,
                    source: params.source.to_string(),
                    time: time_str.clone(),
                    expires: expires_str.clone(),
                    source_id: params.source_id.map(str::to_string),
                };
                let json_bytes = meta.to_json().into_bytes();
                let json_temp = history::next_part_path(dir, &json_name);
                if let Err(e) =
                    history::atomic_write_file(&json_temp, &json_dest, &json_bytes, true)
                {
                    let _ = fs::remove_file(&png_dest);
                    return Err(format!(
                        "Cannot write Agent Store metadata '{}': {e}",
                        json_dest.display()
                    ));
                }
                let entry = AgentEntry {
                    meta,
                    path: png_dest,
                    sidecar_path: json_dest,
                    ticks,
                    expires_ticks,
                    total_bytes: (params.png_bytes.len() + json_bytes.len()) as u64,
                };
                let mut keep_ids: Vec<&str> = Vec::with_capacity(protected_ids.len() + 1);
                keep_ids.extend_from_slice(protected_ids);
                keep_ids.push(entry.meta.id.as_str());
                let _ =
                    prune_and_scan_protected_at(dir, now_ticks, max_items, max_bytes, &keep_ids);
                return Ok(entry);
            }
            Err(e) if history::is_already_exists_os_error(&e) => {
                ticks = ticks.saturating_add(1);
            }
            Err(e) => {
                return Err(format!(
                    "Cannot write capture to Agent Store '{}': {e}",
                    dir.display()
                ));
            }
        }
    }
    Err("Cannot allocate a unique filename in Agent Store.".into())
}

/// Strictly read-only lookup of a single canonical Agent Store capture by ID.
/// Never prunes, modifies, or deletes any files on disk.
pub fn lookup_agent_item_at(
    dir: &Path,
    id: &str,
    now_ticks: u64,
) -> Result<AgentEntry, AgentLookupError> {
    let Some((id_ticks, _, _)) = parse_canonical_agent_id(id) else {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    };
    if !verify_plain_dir_or_missing(dir).map_err(AgentLookupError::Runtime)? {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    }
    let png_path = dir.join(format!("{id}.png"));
    let sidecar_path = dir.join(format!("{id}.json"));
    let (Ok(png_meta), Ok(json_meta)) = (
        fs::symlink_metadata(&png_path),
        fs::symlink_metadata(&sidecar_path),
    ) else {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    };
    if !history::is_regular(&png_meta)
        || !history::is_regular(&json_meta)
        || json_meta.len() > 64 * 1024
    {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    }
    let raw = fs::read_to_string(&sidecar_path).map_err(|_| {
        AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        ))
    })?;
    let meta = AgentMeta::from_json(&raw).map_err(|_| {
        AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        ))
    })?;
    if meta.id != id {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    }
    let expires_ticks = history::parse_utc(&meta.expires)
        .unwrap_or_else(|| id_ticks.saturating_add(AGENT_TTL_TICKS));
    if now_ticks >= expires_ticks {
        return Err(AgentLookupError::MissingOrExpired(format!(
            "Capture '{id}' is expired or not found in the Agent Store."
        )));
    }
    Ok(AgentEntry {
        meta,
        path: png_path,
        sidecar_path,
        ticks: id_ticks,
        expires_ticks,
        total_bytes: png_meta.len().saturating_add(json_meta.len()),
    })
}

/// Reads an optional sibling `<stem>.json` sidecar ONLY when `png_path` lives directly inside
/// `canonical_agent_dir` and has a canonical Agent Store stem. Never reads sidecars outside the
/// Agent Store.
pub fn read_agent_sidecar_if_in_store(png_path: &Path, agent_dir: &Path) -> Option<AgentMeta> {
    let parent = png_path.parent()?;
    let canon_parent = fs::canonicalize(parent).ok()?;
    let canon_agent = fs::canonicalize(agent_dir).ok()?;
    if canon_parent != canon_agent {
        return None;
    }
    let stem = png_path.file_stem()?.to_str()?;
    if !is_canonical_agent_id(stem) {
        return None;
    }
    let sidecar = agent_dir.join(format!("{stem}.json"));
    let meta = fs::symlink_metadata(&sidecar).ok()?;
    if !history::is_regular(&meta) || meta.len() > 64 * 1024 {
        return None;
    }
    let raw = fs::read_to_string(&sidecar).ok()?;
    let parsed = AgentMeta::from_json(&raw).ok()?;
    (parsed.id == stem).then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "screenz-cli-agent-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn agent_captures_over_250_never_evict_or_modify_user_history() {
        let tmp = TempDir::new();
        let history_dir = tmp.0.join("history");
        let agent_dir = tmp.0.join("agent");

        // Seed user History with 5 captures.
        let mut history_before = Vec::new();
        for i in 0..5u32 {
            let bytes = format!("user-history-png-{i}").into_bytes();
            let (p, _) = history::write_history_png(&history_dir, 800 + i, 600, &bytes).unwrap();
            history_before.push((p, bytes));
        }

        // Write 260 captures into the Agent Store.
        let base_ticks = 134_116_992_000_000_000u64;
        let mut ids = Vec::new();
        for i in 0..260u64 {
            let entry = write_agent_item_at(
                &agent_dir,
                base_ticks + i * 10_000_000,
                AGENT_MAX_ITEMS,
                AGENT_MAX_BYTES,
                &WriteParams {
                    width: 640,
                    height: 480,
                    scale: Some(1.5),
                    origin: Some([100, 200]),
                    source: "Test Window",
                    source_id: None,
                    png_bytes: b"\x89PNG\r\n\x1a\nagent-payload",
                },
            )
            .unwrap();
            ids.push(entry.meta.id);
        }

        // Agent Store must be capped at 200 items, keeping the newest 200 and evicting the oldest 60.
        let remaining = prune_and_scan_at(
            &agent_dir,
            base_ticks + 260 * 10_000_000,
            AGENT_MAX_ITEMS,
            AGENT_MAX_BYTES,
        )
        .unwrap();
        assert_eq!(remaining.len(), AGENT_MAX_ITEMS);
        assert_eq!(remaining[0].meta.id, ids[259]);
        assert_eq!(remaining[199].meta.id, ids[60]);
        assert!(!agent_dir.join(format!("{}.png", ids[0])).exists());
        assert!(!agent_dir.join(format!("{}.json", ids[0])).exists());
        assert!(agent_dir.join(format!("{}.png", ids[259])).exists());
        assert!(agent_dir.join(format!("{}.json", ids[259])).exists());

        // User History must be completely untouched: every file exists with identical contents.
        let history_after = history::scan_history(&history_dir).unwrap();
        assert_eq!(history_after.len(), 5);
        for (path, expected_bytes) in &history_before {
            assert!(path.exists(), "history file missing: {}", path.display());
            assert_eq!(&fs::read(path).unwrap(), expected_bytes);
        }
    }

    #[test]
    fn agent_store_enforces_24h_ttl_and_byte_cap_and_sidecar_fields() {
        let tmp = TempDir::new();
        let dir = tmp.0.join("agent");
        let t0 = 134_116_992_000_000_000u64; // 2026-01-01T00:00:00Z

        let e1 = write_agent_item_at(
            &dir,
            t0,
            AGENT_MAX_ITEMS,
            10_000,
            &WriteParams {
                width: 1920,
                height: 1080,
                scale: Some(1.25),
                origin: Some([-1920, 40]),
                source: "Editor \"Main\"",
                source_id: None,
                png_bytes: &vec![0xAA; 4_000],
            },
        )
        .unwrap();
        assert_eq!(e1.meta.origin, Some([-1920, 40]));
        assert_eq!(e1.meta.time, "2026-01-01T00:00:00Z");
        assert_eq!(e1.meta.expires, "2026-01-02T00:00:00Z");

        // Sidecar JSON contains all required fields.
        let sidecar = fs::read_to_string(&e1.sidecar_path).unwrap();
        let parsed = AgentMeta::from_json(&sidecar).unwrap();
        assert_eq!(parsed, e1.meta);

        // Two more 4000-byte items exceed 10_000-byte cap -> oldest (e1) gets evicted.
        let e2 = write_agent_item_at(
            &dir,
            t0 + 10_000_000,
            AGENT_MAX_ITEMS,
            10_000,
            &WriteParams {
                width: 800,
                height: 600,
                scale: Some(1.0),
                origin: None,
                source: "scroll",
                source_id: None,
                png_bytes: &vec![0xBB; 4_000],
            },
        )
        .unwrap();
        let e3 = write_agent_item_at(
            &dir,
            t0 + 20_000_000,
            AGENT_MAX_ITEMS,
            10_000,
            &WriteParams {
                width: 800,
                height: 600,
                scale: Some(1.0),
                origin: Some([0, 0]),
                source: "monitor 1",
                source_id: None,
                png_bytes: &vec![0xCC; 4_000],
            },
        )
        .unwrap();
        let kept = prune_and_scan_at(&dir, t0 + 30_000_000, AGENT_MAX_ITEMS, 10_000).unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].meta.id, e3.meta.id);
        assert_eq!(kept[1].meta.id, e2.meta.id);
        assert!(!e1.path.exists());

        // Past 24-hour TTL, read-only lookup returns MissingOrExpired without deleting files,
        // and prune removes expired files.
        let after_24h = t0 + AGENT_TTL_TICKS + 30_000_000;
        let err = lookup_agent_item_at(&dir, &e3.meta.id, after_24h).unwrap_err();
        assert!(matches!(err, AgentLookupError::MissingOrExpired(_)));
        assert!(e3.path.exists(), "lookup must be read-only");
        let after_prune = prune_and_scan_at(&dir, after_24h, AGENT_MAX_ITEMS, 10_000).unwrap();
        assert!(after_prune.is_empty());
        assert!(!e3.path.exists());
        assert!(!e3.sidecar_path.exists());
    }

    #[test]
    fn prunes_stale_corrupt_sidecars_orphan_pngs_and_part_files_without_touching_foreign_files() {
        let tmp = TempDir::new();
        let dir = tmp.0.join("agent");
        fs::create_dir_all(&dir).unwrap();
        let t0 = 134_116_992_000_000_000u64;
        let after_24h = t0 + AGENT_TTL_TICKS + 10_000_000;

        let corrupt_id = format_agent_id(t0, 100, 100);
        let orphan_png_id = format_agent_id(t0 + 1, 100, 100);
        let orphan_json_id = format_agent_id(t0 + 2, 100, 100);
        let part_file = dir.join(format!("{corrupt_id}.png.1234.0.part"));
        let corrupt_png = dir.join(format!("{corrupt_id}.png"));
        let corrupt_json = dir.join(format!("{corrupt_id}.json"));
        let orphan_png = dir.join(format!("{orphan_png_id}.png"));
        let orphan_json = dir.join(format!("{orphan_json_id}.json"));
        let foreign_pkg = dir.join("package.json");
        let foreign_notes = dir.join("notes.png");

        fs::write(&corrupt_png, b"png").unwrap();
        fs::write(&corrupt_json, b"{not valid json").unwrap();
        fs::write(&orphan_png, b"orphan-png").unwrap();
        fs::write(&orphan_json, b"{}").unwrap();
        fs::write(&part_file, b"partial").unwrap();
        fs::write(&foreign_pkg, b"{\"name\":\"keep\"}").unwrap();
        fs::write(&foreign_notes, b"keep-png").unwrap();

        // Before 24h TTL: in-flight/recent canonical artifacts are preserved.
        let _ = prune_and_scan_at(&dir, t0 + 10_000_000, AGENT_MAX_ITEMS, AGENT_MAX_BYTES).unwrap();
        assert!(part_file.exists());
        assert!(corrupt_json.exists());
        assert!(orphan_png.exists());

        // Past 24h TTL: stale corrupt/orphan canonical files and `.part` files are cleaned up,
        // while unrelated files are NEVER touched.
        let _ = prune_and_scan_at(&dir, after_24h, AGENT_MAX_ITEMS, AGENT_MAX_BYTES).unwrap();
        assert!(!corrupt_png.exists());
        assert!(!corrupt_json.exists());
        assert!(!orphan_png.exists());
        assert!(!orphan_json.exists());
        assert!(!part_file.exists());
        assert!(foreign_pkg.exists());
        assert!(foreign_notes.exists());
    }
}
