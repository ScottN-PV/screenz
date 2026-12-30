use std::{
    fs,
    path::{Path, PathBuf},
};

use screenz_core::Bgra8Image;

use crate::{agent, history, json, png};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Units {
    Unit,
    Permille,
    Px,
}

impl Units {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "unit" => Ok(Self::Unit),
            "permille" => Ok(Self::Permille),
            "px" => Ok(Self::Px),
            other => Err(format!(
                "Invalid --units '{other}'. Expected unit, permille, or px."
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PadSpec {
    Px(u32),
    Percent(f64),
}

impl PadSpec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(pct_str) = trimmed.strip_suffix('%') {
            let v = pct_str
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1000.0)
                .ok_or_else(|| {
                    format!(
                        "Invalid --pad '{raw}'. Expected non-negative pixels or percentage (for example 16 or 5%)."
                    )
                })?;
            Ok(Self::Percent(v))
        } else {
            let v = trimmed
                .parse::<u32>()
                .ok()
                .filter(|&v| v <= 16384)
                .ok_or_else(|| {
                    format!(
                        "Invalid --pad '{raw}'. Expected non-negative pixels or percentage (for example 16 or 5%)."
                    )
                })?;
            Ok(Self::Px(v))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxSpec {
    pub top: f64,
    pub left: f64,
    pub bottom: f64,
    pub right: f64,
}

impl BoxSpec {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut top = None;
        let mut left = None;
        let mut bottom = None;
        let mut right = None;
        for part in raw.split(',') {
            let (k, v) = part.split_once('=').ok_or_else(|| {
                format!("Invalid --box '{raw}'. Expected top=<v>,left=<v>,bottom=<v>,right=<v>.")
            })?;
            let val = v
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("Invalid numeric value '{v}' in --box '{raw}'."))?;
            let slot = match k.trim() {
                "top" => &mut top,
                "left" => &mut left,
                "bottom" => &mut bottom,
                "right" => &mut right,
                other => {
                    return Err(format!(
                        "Unknown key '{other}' in --box '{raw}'. Expected top, left, bottom, right."
                    ));
                }
            };
            if slot.is_some() {
                return Err(format!("Duplicate key '{}' in --box '{raw}'.", k.trim()));
            }
            *slot = Some(val);
        }
        let (Some(top), Some(left), Some(bottom), Some(right)) = (top, left, bottom, right) else {
            return Err(format!(
                "Incomplete --box '{raw}'. Must specify top, left, bottom, and right."
            ));
        };
        if top >= bottom {
            return Err(format!(
                "Invalid --box '{raw}': top ({top}) must be less than bottom ({bottom})."
            ));
        }
        if left >= right {
            return Err(format!(
                "Invalid --box '{raw}': left ({left}) must be less than right ({right})."
            ));
        }
        Ok(Self {
            top,
            left,
            bottom,
            right,
        })
    }

    pub fn validate_units(self, units: Units) -> Result<(), String> {
        match units {
            Units::Unit => {
                if self.top < 0.0 || self.left < 0.0 || self.bottom > 1.0 || self.right > 1.0 {
                    return Err(format!(
                        "Box values ({},{},{},{}) are outside 0.0..=1.0 for --units unit (use --units permille or --units px).",
                        self.top, self.left, self.bottom, self.right
                    ));
                }
            }
            Units::Permille => {
                if self.top < 0.0 || self.left < 0.0 || self.bottom > 1000.0 || self.right > 1000.0
                {
                    return Err(format!(
                        "Box values ({},{},{},{}) are outside 0..=1000 for --units permille (use --units px for pixel coordinates).",
                        self.top, self.left, self.bottom, self.right
                    ));
                }
            }
            Units::Px => {}
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn clamp_coord_i128(v: f64) -> i128 {
    // Bound extreme floats (e.g., +/-1e300) well within i64 range while staying far outside
    // any valid image dimension, preventing overflow in downstream subtraction and padding.
    const LIMIT: f64 = 1_000_000_000_000.0;
    v.clamp(-LIMIT, LIMIT) as i128
}

/// Converts `spec` into full-resolution pixel bounds by validating unit bounds, rounding outward,
/// applying optional padding with overflow-safe arithmetic, and clamping to `0..img_w` x `0..img_h`.
pub fn resolve_box(
    spec: BoxSpec,
    img_w: u32,
    img_h: u32,
    units: Units,
    pad: Option<PadSpec>,
) -> Result<CropRect, String> {
    if spec.top >= spec.bottom || spec.left >= spec.right {
        return Err("Crop box must satisfy top < bottom and left < right.".into());
    }
    spec.validate_units(units)?;

    let wf = f64::from(img_w);
    let hf = f64::from(img_h);
    let (x0, x1, y0, y1) = match units {
        Units::Unit => (
            spec.left * wf,
            spec.right * wf,
            spec.top * hf,
            spec.bottom * hf,
        ),
        Units::Permille => (
            spec.left * wf / 1000.0,
            spec.right * wf / 1000.0,
            spec.top * hf / 1000.0,
            spec.bottom * hf / 1000.0,
        ),
        Units::Px => (spec.left, spec.right, spec.top, spec.bottom),
    };
    let mut px_left = clamp_coord_i128(x0.floor());
    let mut px_right = clamp_coord_i128(x1.ceil());
    let mut px_top = clamp_coord_i128(y0.floor());
    let mut px_bottom = clamp_coord_i128(y1.ceil());

    if let Some(p) = pad {
        let (pad_x, pad_y) = match p {
            PadSpec::Px(n) => (i128::from(n), i128::from(n)),
            PadSpec::Percent(pct) => {
                let bw = px_right.saturating_sub(px_left).max(0) as f64;
                let bh = px_bottom.saturating_sub(px_top).max(0) as f64;
                (
                    clamp_coord_i128((bw * pct / 100.0).ceil()),
                    clamp_coord_i128((bh * pct / 100.0).ceil()),
                )
            }
        };
        px_left = px_left.saturating_sub(pad_x);
        px_right = px_right.saturating_add(pad_x);
        px_top = px_top.saturating_sub(pad_y);
        px_bottom = px_bottom.saturating_add(pad_y);
    }

    let left = px_left.clamp(0, i128::from(img_w)) as u32;
    let right = px_right.clamp(0, i128::from(img_w)) as u32;
    let top = px_top.clamp(0, i128::from(img_h)) as u32;
    let bottom = px_bottom.clamp(0, i128::from(img_h)) as u32;
    if right <= left || bottom <= top {
        return Err("Crop box does not intersect the image bounds.".into());
    }
    Ok(CropRect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// Computes `(y, height)` slices covering `0..image_height` with `max_height` and `overlap`.
pub fn slice_pages(image_height: u32, max_height: u32, overlap: u32) -> Vec<(u32, u32)> {
    if image_height == 0 || max_height == 0 {
        return Vec::new();
    }
    if image_height <= max_height {
        return vec![(0, image_height)];
    }
    let step = max_height.saturating_sub(overlap).max(1);
    let mut slices = Vec::new();
    let mut y = 0u32;
    loop {
        let h = max_height.min(image_height - y);
        slices.push((y, h));
        if y + h >= image_height {
            break;
        }
        y += step;
    }
    slices
}

pub struct ResolvedInput {
    pub path: PathBuf,
    pub label: String,
    pub source_id: Option<String>,
    pub scale: Option<f64>,
    pub origin: Option<[i32; 2]>,
    pub strict: bool,
    pub edited: bool,
    pub preloaded_png: Option<Vec<u8>>,
}

fn looks_like_file_path(raw: &str) -> bool {
    raw.contains('\\')
        || raw.contains('/')
        || raw.contains(':')
        || raw
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("png"))
}

pub(crate) fn resolve_agent_full_res(
    agent_dir: &Path,
    id: &str,
    now_ticks: u64,
    depth: u8,
) -> Result<ResolvedInput, (u8, String)> {
    if depth > 4 {
        return Err((
            3,
            format!("Capture '{id}' has an invalid source reference in the Agent Store."),
        ));
    }
    // Strictly read-only lookup inside agent_dir.
    let entry = agent::lookup_agent_item_at(agent_dir, id, now_ticks).map_err(|e| match e {
        agent::AgentLookupError::MissingOrExpired(msg) => (3, msg),
        agent::AgentLookupError::Runtime(msg) => (1, msg),
    })?;
    if let Some(full_id) = &entry.meta.source_id {
        return resolve_agent_full_res(agent_dir, full_id, now_ticks, depth + 1);
    }
    Ok(ResolvedInput {
        path: entry.path,
        label: entry.meta.id.clone(),
        source_id: Some(entry.meta.id),
        scale: entry.meta.scale,
        origin: entry.meta.origin,
        strict: true,
        edited: false,
        preloaded_png: None,
    })
}

fn parse_internal_history_part_key(
    lower_name: &str,
) -> Option<screenz_core::history_edits::CaptureKey> {
    use screenz_core::history_edits::CaptureKey;
    // Strip trailing `.<pid>.<seq>.part` if present.
    let base = if let Some(stem) = lower_name.strip_suffix(".part")
        && let Some((rest, seq)) = stem.rsplit_once('.')
        && let Some((base, pid)) = rest.rsplit_once('.')
        && !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
    {
        if let Some((key, _)) = CaptureKey::parse_png_name(base) {
            return Some(key);
        }
        base
    } else {
        lower_name
    };
    if let Some(ticks) = screenz_core::history_edits::parse_permanent_pending_name(base) {
        return Some(CaptureKey {
            ticks,
            width: 1,
            height: 1,
        });
    }
    if let Some(prefix) = base.strip_suffix(".thumb.png") {
        let png_name = format!("{prefix}.png");
        if let Some((key, false)) = CaptureKey::parse_png_name(&png_name) {
            return Some(key);
        }
    }
    for suffix in [".marks", ".ocr", ".ocr.busy", ".share"] {
        if let Some(png_name) = base.strip_suffix(suffix)
            && let Some((key, false)) = CaptureKey::parse_png_name(png_name)
        {
            return Some(key);
        }
    }
    None
}

fn path_exists_or_error(path: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

fn resolve_history_for_ops(
    hdir: &Path,
    core_key: screenz_core::history_edits::CaptureKey,
    requested_flat: bool,
) -> Result<ResolvedInput, (u8, String)> {
    match history::resolve_history_capture_with_bytes(hdir, core_key, MAX_PNG_FILE_BYTES) {
        Ok(resolved) => {
            if !resolved.edited && requested_flat {
                return Err((1, history::edits_not_ready_text()));
            }
            Ok(ResolvedInput {
                label: resolved.path.to_string_lossy().into_owned(),
                path: resolved.path,
                source_id: None,
                scale: None,
                origin: None,
                strict: true,
                edited: resolved.edited,
                preloaded_png: resolved.png_bytes,
            })
        }
        Err(reason) => Err((1, history::edits_refusal_text(reason))),
    }
}

/// Resolves `<id-or-file>` to the full-resolution source PNG without pruning or modifying any
/// directory. Sibling sidecars are inspected ONLY when the input file resides directly inside the
/// canonical `agent_dir`.
pub fn resolve_input(
    raw: &str,
    agent_dir: &Path,
    history_dir: Option<&Path>,
    now_ticks: u64,
) -> Result<ResolvedInput, (u8, String)> {
    if raw.is_empty() {
        return Err((2, "Input <id-or-file> cannot be empty.".into()));
    }
    if history::has_stream_suffix(raw) {
        return Err((1, "Alternate data stream paths are not supported.".into()));
    }
    if !looks_like_file_path(raw) && !Path::new(raw).is_file() {
        match resolve_agent_full_res(agent_dir, raw, now_ticks, 0) {
            Ok(resolved) => return Ok(resolved),
            Err((3, msg)) => {
                if raw.starts_with("screenz-")
                    && let Some(hdir) = history_dir
                {
                    let fname = format!("{raw}.png");
                    if let Some((core_key, is_flat)) =
                        screenz_core::history_edits::CaptureKey::parse_png_name(&fname)
                    {
                        let orig = hdir.join(core_key.original_name());
                        if let Ok(meta) = fs::symlink_metadata(&orig)
                            && history::is_regular(&meta)
                        {
                            return resolve_history_for_ops(hdir, core_key, is_flat);
                        }
                    }
                }
                return Err((3, msg));
            }
            Err(other) => return Err(other),
        }
    }

    let abs = history::resolve_full_path(Path::new(raw)).map_err(|e| (1, e))?;

    // Open the target first, then ask Windows for its normalized final path on the open handle
    // (resolving uppercase spelling, 8.3 short names, trailing dots/spaces, junctions, and symlinks).
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = match fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(Path::new(raw))
    {
        Ok(f) => f,
        Err(e) => {
            if let Some(raw_name) = abs.file_name().and_then(|n| n.to_str()) {
                let cleaned = raw_name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
                if let Some((core_key, is_flat)) =
                    screenz_core::history_edits::CaptureKey::parse_png_name(&cleaned)
                {
                    let in_history_dir = history_dir
                        .and_then(|hdir| history::final_path_for_dir(hdir).ok())
                        .is_some_and(|canon_hdir| {
                            abs.parent()
                                .and_then(|p| history::final_path_for_dir(p).ok())
                                .is_some_and(|p| {
                                    history::same_win_path_ignore_case(&p, &canon_hdir)
                                })
                        });
                    if is_flat {
                        // Missing `.flat.png` inside History while `.marks` or original exists ->
                        // return `edits_not_ready` instead of a generic open error.
                        if e.kind() == std::io::ErrorKind::NotFound
                            && in_history_dir
                            && let Some(hdir) = history_dir
                        {
                            let orig = hdir.join(core_key.original_name());
                            if history::verify_regular_file_handle(&orig).is_ok() {
                                return resolve_history_for_ops(hdir, core_key, true);
                            }
                            return Err((1, history::edits_not_ready_text()));
                        }
                    } else if in_history_dir {
                        if let Some(hdir) = history_dir {
                            return resolve_history_for_ops(hdir, core_key, false);
                        }
                    } else if let Some(parent) = abs.parent()
                        && (path_exists_or_error(&parent.join(core_key.marks_name()))
                            || path_exists_or_error(
                                &parent.join(core_key.permanent_pending_name()),
                            ))
                    {
                        return resolve_history_for_ops(parent, core_key, false);
                    }
                }
            }
            return Err((
                1,
                format!("Cannot open input image '{}': {e}", abs.display()),
            ));
        }
    };

    let meta = file.metadata().map_err(|e| {
        (
            1,
            format!("Cannot read metadata for '{}': {e}", abs.display()),
        )
    })?;
    if !meta.is_file() {
        return Err((1, format!("Input path '{}' is not a file.", abs.display())));
    }

    let final_path = history::final_path_for_file(&file).map_err(|e| {
        (
            1,
            format!("Cannot resolve final path for '{}': {e}", abs.display()),
        )
    })?;
    if history::has_stream_suffix(&final_path.to_string_lossy()) {
        return Err((1, "Alternate data stream paths are not supported.".into()));
    }

    if let Some(hdir) = history_dir
        && let Ok(canon_hdir) = history::final_path_for_dir(hdir)
        && history::is_inside_win_dir_ignore_case(&final_path, &canon_hdir)
    {
        drop(file);
        let direct_child = final_path
            .parent()
            .is_some_and(|p| history::same_win_path_ignore_case(p, &canon_hdir));
        if direct_child
            && let Some(file_name) = final_path.file_name().and_then(|n| n.to_str())
            && let Some((core_key, is_flat)) =
                screenz_core::history_edits::CaptureKey::parse_png_name(
                    &file_name.to_ascii_lowercase(),
                )
        {
            return resolve_history_for_ops(hdir, core_key, is_flat);
        }
        return Err((
            1,
            format!(
                "Cannot read internal Screenz History file '{}'. Pass a History capture ID or capture PNG path.",
                abs.display()
            ),
        ));
    }

    // Enforce edited-capture and internal-part rules regardless of how the History folder was
    // reached (for example through a UNC share, `\\localhost\C$\...`, or a mapped drive letter):
    // inspect the final filename and its sibling files in `final_path.parent()`.
    #[cfg(test)]
    run_after_open_alias_hook(&final_path);
    let mut capture_sibling_check: Option<(
        PathBuf,
        String,
        screenz_core::history_edits::CaptureKey,
    )> = None;
    if let Some(final_parent) = final_path.parent()
        && let Some(raw_name) = final_path.file_name().and_then(|n| n.to_str())
    {
        let lower_name = raw_name.to_ascii_lowercase();
        if let Some((core_key, is_flat)) =
            screenz_core::history_edits::CaptureKey::parse_png_name(&lower_name)
        {
            if path_exists_or_error(&final_parent.join(core_key.marks_name()))
                || path_exists_or_error(&final_parent.join(core_key.permanent_pending_name()))
            {
                drop(file);
                return resolve_history_for_ops(final_parent, core_key, is_flat);
            }
            capture_sibling_check =
                Some((final_parent.to_path_buf(), raw_name.to_owned(), core_key));
        } else if let Some(core_key) = parse_internal_history_part_key(&lower_name)
            && (path_exists_or_error(&final_parent.join(core_key.original_name()))
                || path_exists_or_error(&final_parent.join(core_key.marks_name()))
                || path_exists_or_error(&final_parent.join(core_key.permanent_pending_name())))
        {
            drop(file);
            return Err((
                1,
                format!(
                    "Cannot read internal Screenz History file '{}'. Pass a History capture ID or capture PNG path.",
                    abs.display()
                ),
            ));
        }
    }

    // Only inspect a sibling sidecar if the resolved file is directly inside the canonical `agent_dir`.
    let display_final = history::strip_extended_prefix(&final_path);
    if let Some(sidecar) = agent::read_agent_sidecar_if_in_store(&display_final, agent_dir) {
        drop(file);
        if let Some(full_id) = &sidecar.source_id {
            return resolve_agent_full_res(agent_dir, full_id, now_ticks, 0);
        }
        return Ok(ResolvedInput {
            label: abs.to_string_lossy().into_owned(),
            path: abs,
            source_id: Some(sidecar.id),
            scale: sidecar.scale,
            origin: sidecar.origin,
            strict: true,
            edited: false,
            preloaded_png: None,
        });
    }

    // Decode from the exact already-open handle verified above.
    // For capture-named files read via an alias/share path, re-verify handle identity + sibling
    // marks/marker AFTER reading so a pre-opened FILE_SHARE_DELETE handle can never serve an old
    // unredacted original after an overlapping permanent-edit job replaces or deletes it.
    let mut file = file;
    let bytes = history::read_open_file_ref_bounded(&mut file, meta.len(), MAX_PNG_FILE_BYTES)
        .map_err(|e| (1, format!("Cannot read PNG file '{}': {e}", abs.display())))?;

    if let Some((final_parent, raw_name, core_key)) = capture_sibling_check {
        if path_exists_or_error(&final_parent.join(core_key.marks_name()))
            || path_exists_or_error(&final_parent.join(core_key.permanent_pending_name()))
        {
            return Err((
                1,
                format!(
                    "{} ({})",
                    screenz_core::history_edits::EDITS_NOT_READY_MESSAGE,
                    screenz_core::history_edits::EDITS_NOT_READY_CODE
                ),
            ));
        }
        let handle_id = history::file_identity(&file).map_err(|_| {
            (
                1,
                format!(
                    "{} ({})",
                    screenz_core::history_edits::CAPTURE_UNREADABLE_MESSAGE,
                    screenz_core::history_edits::CAPTURE_UNREADABLE_CODE
                ),
            )
        })?;
        let fresh_id =
            history::open_path_identity(&final_parent.join(&raw_name)).map_err(|_| {
                (
                    1,
                    format!(
                        "{} ({})",
                        screenz_core::history_edits::CAPTURE_UNREADABLE_MESSAGE,
                        screenz_core::history_edits::CAPTURE_UNREADABLE_CODE
                    ),
                )
            })?;
        if handle_id.link_count == 0 || fresh_id.link_count == 0 || !handle_id.same_file(fresh_id) {
            return Err((
                1,
                format!(
                    "{} ({})",
                    screenz_core::history_edits::CAPTURE_UNREADABLE_MESSAGE,
                    screenz_core::history_edits::CAPTURE_UNREADABLE_CODE
                ),
            ));
        }
    }

    Ok(ResolvedInput {
        label: abs.to_string_lossy().into_owned(),
        path: abs,
        source_id: None,
        scale: None,
        origin: None,
        strict: false,
        edited: false,
        preloaded_png: Some(bytes),
    })
}

pub(crate) const MAX_PNG_FILE_BYTES: u64 = 400 << 20;

fn decode_png_bytes(path: &Path, bytes: &[u8]) -> Result<Bgra8Image, (u8, String)> {
    png::decode_png_bgra(bytes).map_err(|e| {
        (
            1,
            format!("Cannot decode PNG file '{}': {e}", path.display()),
        )
    })
}

/// Strict PNG loader (refuses reparse points on the open handle, 400 MiB limit).
/// Used for Agent Store items, History items, and every MCP input.
pub fn load_png_image_strict(path: &Path) -> Result<Bgra8Image, (u8, String)> {
    let bytes = history::read_regular_file_bounded(path, MAX_PNG_FILE_BYTES)
        .map_err(|e| (1, format!("Cannot read PNG file '{}': {e}", path.display())))?;
    decode_png_bytes(path, &bytes)
}

/// User-file PNG loader (follows symlinks, junctions, and OneDrive placeholders; 400 MiB limit).
/// Used only for non-MCP CLI user-typed file paths outside the Agent Store and History.
pub fn load_png_image_user(path: &Path) -> Result<Bgra8Image, (u8, String)> {
    let bytes = history::read_user_file_bounded(path, MAX_PNG_FILE_BYTES)
        .map_err(|e| (1, format!("Cannot read PNG file '{}': {e}", path.display())))?;
    decode_png_bytes(path, &bytes)
}

pub struct SavedCapture {
    pub id: Option<String>,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub origin: Option<[i32; 2]>,
    pub source: String,
    pub time: String,
    pub expires: Option<String>,
    pub source_id: Option<String>,
    pub source_width: Option<u32>,
    pub source_height: Option<u32>,
}

impl SavedCapture {
    pub fn to_json(&self) -> String {
        let masked_source = crate::mask_secret_text(&self.source);
        let mut s = format!(
            "{{\"id\":{},\"path\":{},\"width\":{},\"height\":{},\"scale\":{},\"origin\":{},\"source\":{},\"time\":{},\"expires\":{}",
            json::format_opt_str(self.id.as_deref()),
            json::escape(&self.path.to_string_lossy()),
            self.width,
            self.height,
            json::format_scale(Some(self.scale)),
            json::format_origin(self.origin),
            json::escape(&masked_source),
            json::escape(&self.time),
            json::format_opt_str(self.expires.as_deref()),
        );
        if let Some(src_id) = &self.source_id {
            s.push_str(&format!(
                ",\"source_id\":{},\"source_width\":{},\"source_height\":{}",
                json::escape(src_id),
                self.source_width.unwrap_or(self.width),
                self.source_height.unwrap_or(self.height),
            ));
        }
        s.push('}');
        s
    }
}

/// Encoded PNG output returned alongside JSON metadata for MCP inline image attachment.
#[derive(Debug)]
pub(crate) struct OutputPng {
    pub label: String,
    pub id: Option<String>,
    pub size_bytes: usize,
    pub bytes: Option<Vec<u8>>,
}

/// Saves a captured image according to `--out` and `--max-dim` rules.
/// Never writes to user History: without `--out` (and always for the full-res backing of
/// `--max-dim`), writes into `agent_dir`.
#[allow(clippy::too_many_arguments)]
pub fn save_capture_outputs(
    image: &Bgra8Image,
    preserve_premul_alpha: bool,
    scale: f64,
    origin: Option<[i32; 2]>,
    source: &str,
    out: Option<&Path>,
    max_dim: Option<u32>,
    agent_dir: &Path,
    now_ticks: u64,
) -> Result<SavedCapture, (u8, String)> {
    save_capture_outputs_with_png(
        image,
        preserve_premul_alpha,
        scale,
        origin,
        source,
        out,
        max_dim,
        agent_dir,
        now_ticks,
        0,
    )
    .map(|(saved, _)| saved)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn save_capture_outputs_with_png(
    image: &Bgra8Image,
    preserve_premul_alpha: bool,
    scale: f64,
    origin: Option<[i32; 2]>,
    source: &str,
    out: Option<&Path>,
    max_dim: Option<u32>,
    agent_dir: &Path,
    now_ticks: u64,
    inline_max_bytes: usize,
) -> Result<(SavedCapture, OutputPng), (u8, String)> {
    let full_w = image.width();
    let full_h = image.height();
    let full_png = png::encode_png(image, preserve_premul_alpha).map_err(|e| (1, e))?;

    if let Some(limit) = max_dim {
        // Always save full-res PNG into Agent Store first.
        let full_entry = agent::write_agent_item_at(
            agent_dir,
            now_ticks,
            agent::AGENT_MAX_ITEMS,
            agent::AGENT_MAX_BYTES,
            &agent::WriteParams {
                width: full_w,
                height: full_h,
                scale: Some(scale),
                origin,
                source,
                source_id: None,
                png_bytes: &full_png,
            },
        )
        .map_err(|e| (1, e))?;

        let (overview_png, ov_w, ov_h) =
            png::downscale_encode_png(image, limit, preserve_premul_alpha).map_err(|e| (1, e))?;

        let (ov_id, ov_path) = match out {
            Some(abs_dest) => {
                let written =
                    history::write_explicit_png(abs_dest, &overview_png).map_err(|e| (1, e))?;
                (None, written)
            }
            None => {
                let protected = [full_entry.meta.id.as_str()];
                let ov_entry = agent::write_agent_item_protected_at(
                    agent_dir,
                    now_ticks,
                    agent::AGENT_MAX_ITEMS,
                    agent::AGENT_MAX_BYTES,
                    &protected,
                    &agent::WriteParams {
                        width: ov_w,
                        height: ov_h,
                        scale: Some(scale),
                        origin,
                        source,
                        source_id: Some(&full_entry.meta.id),
                        png_bytes: &overview_png,
                    },
                )
                .map_err(|e| (1, e))?;
                (Some(ov_entry.meta.id), ov_entry.path)
            }
        };

        let size_bytes = overview_png.len();
        let kept = (inline_max_bytes > 0 && size_bytes <= inline_max_bytes).then_some(overview_png);
        let label = ov_id
            .clone()
            .unwrap_or_else(|| ov_path.to_string_lossy().into_owned());
        return Ok((
            SavedCapture {
                id: ov_id.clone(),
                path: ov_path,
                width: ov_w,
                height: ov_h,
                scale,
                origin,
                source: source.to_string(),
                time: full_entry.meta.time,
                expires: Some(full_entry.meta.expires),
                source_id: Some(full_entry.meta.id),
                source_width: Some(full_w),
                source_height: Some(full_h),
            },
            OutputPng {
                label,
                id: ov_id,
                size_bytes,
                bytes: kept,
            },
        ));
    }

    let size_bytes = full_png.len();
    match out {
        Some(abs_dest) => {
            let written = history::write_explicit_png(abs_dest, &full_png).map_err(|e| (1, e))?;
            let kept = (inline_max_bytes > 0 && size_bytes <= inline_max_bytes).then_some(full_png);
            let label = written.to_string_lossy().into_owned();
            Ok((
                SavedCapture {
                    id: None,
                    path: written,
                    width: full_w,
                    height: full_h,
                    scale,
                    origin,
                    source: source.to_string(),
                    time: history::format_utc(now_ticks),
                    expires: None,
                    source_id: None,
                    source_width: None,
                    source_height: None,
                },
                OutputPng {
                    label,
                    id: None,
                    size_bytes,
                    bytes: kept,
                },
            ))
        }
        None => {
            let entry = agent::write_agent_item_at(
                agent_dir,
                now_ticks,
                agent::AGENT_MAX_ITEMS,
                agent::AGENT_MAX_BYTES,
                &agent::WriteParams {
                    width: full_w,
                    height: full_h,
                    scale: Some(scale),
                    origin,
                    source,
                    source_id: None,
                    png_bytes: &full_png,
                },
            )
            .map_err(|e| (1, e))?;
            let kept = (inline_max_bytes > 0 && size_bytes <= inline_max_bytes).then_some(full_png);
            let entry_id = entry.meta.id.clone();
            Ok((
                SavedCapture {
                    id: Some(entry.meta.id),
                    path: entry.path,
                    width: full_w,
                    height: full_h,
                    scale,
                    origin,
                    source: source.to_string(),
                    time: entry.meta.time,
                    expires: Some(entry.meta.expires),
                    source_id: None,
                    source_width: None,
                    source_height: None,
                },
                OutputPng {
                    label: entry_id.clone(),
                    id: Some(entry_id),
                    size_bytes,
                    bytes: kept,
                },
            ))
        }
    }
}

enum CropOutTarget {
    AgentStore,
    SingleFile(PathBuf),
    Dir(PathBuf),
}

fn resolve_crop_out_target(
    out: Option<&Path>,
    box_count: usize,
) -> Result<CropOutTarget, (u8, String)> {
    let Some(dest) = out else {
        return Ok(CropOutTarget::AgentStore);
    };
    if box_count > 1 {
        let dir = history::validate_out_dir(dest)?;
        return Ok(CropOutTarget::Dir(dir));
    }
    let raw = dest.to_string_lossy();
    let is_dir_hint = raw.ends_with('\\')
        || raw.ends_with('/')
        || fs::metadata(dest).is_ok_and(|m| m.is_dir())
        || !dest
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if is_dir_hint {
        if dest.extension().is_some()
            && !fs::metadata(dest).is_ok_and(|m| m.is_dir())
            && !raw.ends_with('\\')
            && !raw.ends_with('/')
        {
            return Err((
                2,
                format!(
                    "Output path '{}' must be a .png file path or a directory.",
                    dest.display()
                ),
            ));
        }
        let dir = history::validate_out_dir(dest)?;
        Ok(CropOutTarget::Dir(dir))
    } else {
        let file = history::validate_out_path(dest)?;
        Ok(CropOutTarget::SingleFile(file))
    }
}

fn check_agent_batch_count(
    count: usize,
    has_source_in_store: bool,
    max_items: usize,
    guidance: &str,
) -> Result<(), (u8, String)> {
    let total = count.saturating_add(usize::from(has_source_in_store));
    if count > max_items || total > max_items {
        return Err((
            2,
            format!(
                "Requested {count} outputs exceeds the Agent Store limit of {max_items} items (preserving the source capture). {guidance}"
            ),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn execute_crop(
    input: &str,
    boxes: &[BoxSpec],
    units: Units,
    pad: Option<PadSpec>,
    out: Option<&Path>,
    json_out: bool,
    agent_dir: &Path,
    history_dir: Option<&Path>,
    now_ticks: u64,
) -> Result<String, (u8, String)> {
    execute_crop_with_limits(
        input,
        boxes,
        units,
        pad,
        out,
        json_out,
        agent_dir,
        history_dir,
        now_ticks,
        agent::AGENT_MAX_ITEMS,
        agent::AGENT_MAX_BYTES,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_crop_with_limits(
    input: &str,
    boxes: &[BoxSpec],
    units: Units,
    pad: Option<PadSpec>,
    out: Option<&Path>,
    json_out: bool,
    agent_dir: &Path,
    history_dir: Option<&Path>,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
) -> Result<String, (u8, String)> {
    if boxes.is_empty() {
        return Err((2, "crop requires at least one --box.".into()));
    }
    let out_target = resolve_crop_out_target(out, boxes.len())?;
    if matches!(out_target, CropOutTarget::AgentStore) && boxes.len() > max_items {
        return Err((
            2,
            format!(
                "Requested {} crop boxes exceeds the Agent Store limit of {max_items} items. Use --out <dir> instead.",
                boxes.len()
            ),
        ));
    }
    let resolved = resolve_input(input, agent_dir, history_dir, now_ticks)?;
    execute_crop_resolved_inner(
        &resolved, boxes, units, pad, out_target, json_out, agent_dir, now_ticks, max_items,
        max_bytes, 0, 0, false,
    )
    .map(|(text, _)| text)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_crop_for_mcp(
    resolved: &ResolvedInput,
    boxes: &[BoxSpec],
    units: Units,
    pad: Option<PadSpec>,
    agent_dir: &Path,
    now_ticks: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    execute_crop_for_mcp_with_limits(
        resolved,
        boxes,
        units,
        pad,
        agent_dir,
        now_ticks,
        agent::AGENT_MAX_ITEMS,
        agent::AGENT_MAX_BYTES,
        inline_max_images,
        inline_max_total_bytes,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_crop_for_mcp_with_limits(
    resolved: &ResolvedInput,
    boxes: &[BoxSpec],
    units: Units,
    pad: Option<PadSpec>,
    agent_dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    if boxes.is_empty() {
        return Err((2, "screenz_crop requires at least one box.".into()));
    }
    execute_crop_resolved_inner(
        resolved,
        boxes,
        units,
        pad,
        CropOutTarget::AgentStore,
        true,
        agent_dir,
        now_ticks,
        max_items,
        max_bytes,
        inline_max_images,
        inline_max_total_bytes,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_crop_resolved_inner(
    resolved: &ResolvedInput,
    boxes: &[BoxSpec],
    units: Units,
    pad: Option<PadSpec>,
    out_target: CropOutTarget,
    json_out: bool,
    agent_dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
    is_mcp: bool,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    if matches!(out_target, CropOutTarget::AgentStore) {
        let guidance = if is_mcp {
            "Request fewer boxes in screenz_crop."
        } else {
            "Use --out <dir> instead."
        };
        check_agent_batch_count(
            boxes.len(),
            resolved.source_id.is_some(),
            max_items,
            guidance,
        )?;
    }

    let full = if let Some(bytes) = &resolved.preloaded_png {
        decode_png_bytes(&resolved.path, bytes)?
    } else if is_mcp || resolved.strict {
        load_png_image_strict(&resolved.path)?
    } else {
        load_png_image_user(&resolved.path)?
    };
    let (src_w, src_h) = (full.width(), full.height());

    // Validate and resolve all boxes before writing any output files.
    let mut rects = Vec::with_capacity(boxes.len());
    for &b in boxes {
        let r = resolve_box(b, src_w, src_h, units, pad).map_err(|e| (2, e))?;
        rects.push(r);
    }

    // Track protected IDs (source + all outputs in this batch) and total batch bytes so a batch
    // never silently evicts the source or its own earlier outputs.
    let mut protected_ids: Vec<String> = Vec::with_capacity(rects.len() + 1);
    let mut protected_bytes = 0u64;
    if let Some(src_id) = &resolved.source_id {
        protected_ids.push(src_id.clone());
        if let Ok(entry) = agent::lookup_agent_item_at(agent_dir, src_id, now_ticks) {
            protected_bytes = entry.total_bytes;
        }
    }
    let mut written_batch_ids: Vec<String> = Vec::new();

    let mut plain_paths = Vec::with_capacity(rects.len());
    let mut json_items = Vec::with_capacity(rects.len());
    let mut outputs = Vec::with_capacity(rects.len());
    let mut kept_inline = 0usize;
    let mut kept_inline_bytes = 0usize;

    for (idx, rect) in rects.iter().enumerate() {
        let cropped =
            png::crop_bgra(&full, rect.x, rect.y, rect.width, rect.height).map_err(|e| (1, e))?;
        let bytes = png::encode_png_straight(&cropped).map_err(|e| (1, e))?;
        let crop_origin = resolved.origin.map(|[ox, oy]| {
            [
                ox.saturating_add(rect.x as i32),
                oy.saturating_add(rect.y as i32),
            ]
        });
        let crop_source = format!(
            "crop {} {},{},{},{}",
            resolved.label, rect.x, rect.y, rect.width, rect.height
        );

        let (id, path, time, expires) = match &out_target {
            CropOutTarget::SingleFile(file) => {
                let p = history::write_explicit_png(file, &bytes).map_err(|e| (1, e))?;
                (None, p, history::format_utc(now_ticks), None)
            }
            CropOutTarget::Dir(dir) => {
                let file = dir.join(format!("crop-{}.png", idx + 1));
                let p = history::write_explicit_png(&file, &bytes).map_err(|e| (1, e))?;
                (None, p, history::format_utc(now_ticks), None)
            }
            CropOutTarget::AgentStore => {
                let write_params = agent::WriteParams {
                    width: rect.width,
                    height: rect.height,
                    scale: resolved.scale,
                    origin: crop_origin,
                    source: &crop_source,
                    source_id: None,
                    png_bytes: &bytes,
                };
                let item_bytes = (bytes.len() as u64)
                    .saturating_add(agent::sidecar_json_len(now_ticks, &write_params));
                let next_bytes = protected_bytes.saturating_add(item_bytes);
                if next_bytes > max_bytes {
                    for id in &written_batch_ids {
                        agent::remove_item_files(agent_dir, id);
                    }
                    let msg = if is_mcp {
                        format!(
                            "Crop batch exceeds the Agent Store size limit ({max_bytes} bytes). Request fewer or smaller boxes in screenz_crop."
                        )
                    } else {
                        format!(
                            "Crop batch exceeds the Agent Store size limit ({max_bytes} bytes). Use --out <dir> instead."
                        )
                    };
                    return Err((2, msg));
                }
                let prot_refs: Vec<&str> = protected_ids.iter().map(String::as_str).collect();
                let entry = agent::write_agent_item_protected_at(
                    agent_dir,
                    now_ticks,
                    max_items,
                    max_bytes,
                    &prot_refs,
                    &write_params,
                )
                .map_err(|e| {
                    for id in &written_batch_ids {
                        agent::remove_item_files(agent_dir, id);
                    }
                    (1, e)
                })?;
                protected_bytes = protected_bytes.saturating_add(entry.total_bytes);
                protected_ids.push(entry.meta.id.clone());
                written_batch_ids.push(entry.meta.id.clone());
                (
                    Some(entry.meta.id),
                    entry.path,
                    entry.meta.time,
                    Some(entry.meta.expires),
                )
            }
        };

        let size_bytes = bytes.len();
        let is_inline = inline_max_images > 0
            && inline_max_total_bytes > 0
            && kept_inline < inline_max_images
            && kept_inline_bytes.saturating_add(size_bytes) <= inline_max_total_bytes;
        let kept = if is_inline {
            kept_inline += 1;
            kept_inline_bytes = kept_inline_bytes.saturating_add(size_bytes);
            Some(bytes)
        } else {
            None
        };
        let out_label = match &id {
            Some(cid) if rects.len() > 1 => format!("crop {} ({cid})", idx + 1),
            Some(cid) => cid.clone(),
            None => format!("crop {}", idx + 1),
        };
        outputs.push(OutputPng {
            label: out_label,
            id: id.clone(),
            size_bytes,
            bytes: kept,
        });

        plain_paths.push(path.to_string_lossy().into_owned());
        if json_out {
            let masked_label = crate::mask_secret_text(&resolved.label);
            let mut item = format!(
                "{{\"id\":{},\"path\":{},\"width\":{},\"height\":{},\"x\":{},\"y\":{},\"origin\":{},\"source\":{},\"source_width\":{},\"source_height\":{},\"time\":{},\"expires\":{}",
                json::format_opt_str(id.as_deref()),
                json::escape(&path.to_string_lossy()),
                rect.width,
                rect.height,
                rect.x,
                rect.y,
                json::format_origin(crop_origin),
                json::escape(&masked_label),
                src_w,
                src_h,
                json::escape(&time),
                json::format_opt_str(expires.as_deref()),
            );
            if let Some(src_id) = &resolved.source_id {
                item.push_str(&format!(",\"source_id\":{}", json::escape(src_id)));
            }
            if rects.len() > 1 {
                item.push_str(&format!(",\"index\":{}", idx + 1));
            }
            if is_mcp {
                item.push_str(&format!(",\"inline\":{is_inline}"));
            }
            if resolved.edited {
                item.push_str(",\"edited\":true");
            }
            item.push('}');
            json_items.push(item);
        }
    }

    if !json_out {
        return Ok((plain_paths.join("\n"), outputs));
    }
    let text = if json_items.len() == 1 {
        json_items.pop().unwrap()
    } else {
        let edited_field = if resolved.edited {
            ",\"edited\":true"
        } else {
            ""
        };
        let masked_label = crate::mask_secret_text(&resolved.label);
        format!(
            "{{\"source\":{},\"width\":{},\"height\":{}{edited_field},\"items\":[{}]}}",
            json::escape(&masked_label),
            src_w,
            src_h,
            json_items.join(","),
        )
    };
    Ok((text, outputs))
}

#[allow(clippy::too_many_arguments)]
pub fn execute_pages(
    input: &str,
    max_height: u32,
    overlap: u32,
    max_dim: Option<u32>,
    out_dir: Option<&Path>,
    json_out: bool,
    agent_dir: &Path,
    history_dir: Option<&Path>,
    now_ticks: u64,
) -> Result<String, (u8, String)> {
    execute_pages_with_limits(
        input,
        max_height,
        overlap,
        max_dim,
        out_dir,
        json_out,
        agent_dir,
        history_dir,
        now_ticks,
        agent::AGENT_MAX_ITEMS,
        agent::AGENT_MAX_BYTES,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_pages_with_limits(
    input: &str,
    max_height: u32,
    overlap: u32,
    max_dim: Option<u32>,
    out_dir: Option<&Path>,
    json_out: bool,
    agent_dir: &Path,
    history_dir: Option<&Path>,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
) -> Result<String, (u8, String)> {
    if max_height == 0 {
        return Err((2, "--max-height must be >= 1.".into()));
    }
    if overlap >= max_height {
        return Err((
            2,
            format!("--overlap ({overlap}) must be less than --max-height ({max_height})."),
        ));
    }
    let validated_dir = match out_dir {
        Some(dir) => Some(history::validate_out_dir(dir)?),
        None => None,
    };
    let resolved = resolve_input(input, agent_dir, history_dir, now_ticks)?;
    execute_pages_resolved_inner(
        &resolved,
        max_height,
        overlap,
        max_dim,
        validated_dir,
        json_out,
        agent_dir,
        now_ticks,
        max_items,
        max_bytes,
        0,
        0,
        false,
    )
    .map(|(text, _)| text)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_pages_for_mcp(
    resolved: &ResolvedInput,
    max_height: u32,
    overlap: u32,
    max_dim: Option<u32>,
    agent_dir: &Path,
    now_ticks: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    execute_pages_for_mcp_with_limits(
        resolved,
        max_height,
        overlap,
        max_dim,
        agent_dir,
        now_ticks,
        agent::AGENT_MAX_ITEMS,
        agent::AGENT_MAX_BYTES,
        inline_max_images,
        inline_max_total_bytes,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_pages_for_mcp_with_limits(
    resolved: &ResolvedInput,
    max_height: u32,
    overlap: u32,
    max_dim: Option<u32>,
    agent_dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    if max_height == 0 {
        return Err((2, "max_height must be >= 1.".into()));
    }
    if overlap >= max_height {
        return Err((
            2,
            format!("overlap ({overlap}) must be less than max_height ({max_height})."),
        ));
    }
    execute_pages_resolved_inner(
        resolved,
        max_height,
        overlap,
        max_dim,
        None,
        true,
        agent_dir,
        now_ticks,
        max_items,
        max_bytes,
        inline_max_images,
        inline_max_total_bytes,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_pages_resolved_inner(
    resolved: &ResolvedInput,
    max_height: u32,
    overlap: u32,
    max_dim: Option<u32>,
    validated_dir: Option<PathBuf>,
    json_out: bool,
    agent_dir: &Path,
    now_ticks: u64,
    max_items: usize,
    max_bytes: u64,
    inline_max_images: usize,
    inline_max_total_bytes: usize,
    is_mcp: bool,
) -> Result<(String, Vec<OutputPng>), (u8, String)> {
    let full = if let Some(bytes) = &resolved.preloaded_png {
        decode_png_bytes(&resolved.path, bytes)?
    } else if is_mcp || resolved.strict {
        load_png_image_strict(&resolved.path)?
    } else {
        load_png_image_user(&resolved.path)?
    };
    let (src_w, src_h) = (full.width(), full.height());

    let slices = slice_pages(src_h, max_height, overlap);
    if validated_dir.is_none() {
        let guidance = if is_mcp {
            "Use a larger max_height in screenz_pages."
        } else {
            "Use --out-dir <dir> instead."
        };
        check_agent_batch_count(
            slices.len(),
            resolved.source_id.is_some(),
            max_items,
            guidance,
        )?;
    }

    let mut protected_ids: Vec<String> = Vec::with_capacity(slices.len() + 1);
    let mut protected_bytes = 0u64;
    if let Some(src_id) = &resolved.source_id {
        protected_ids.push(src_id.clone());
        if let Ok(entry) = agent::lookup_agent_item_at(agent_dir, src_id, now_ticks) {
            protected_bytes = entry.total_bytes;
        }
    }
    let mut written_batch_ids: Vec<String> = Vec::new();

    let mut plain_paths = Vec::with_capacity(slices.len());
    let mut json_pages = Vec::with_capacity(slices.len());
    let mut outputs = Vec::with_capacity(slices.len());
    let mut kept_inline = 0usize;
    let mut kept_inline_bytes = 0usize;

    for (idx, &(y, slice_h)) in slices.iter().enumerate() {
        let index = idx + 1;
        let slice_img = png::crop_bgra(&full, 0, y, src_w, slice_h).map_err(|e| (1, e))?;
        let (bytes, out_w, out_h) = match max_dim {
            Some(limit) => {
                png::downscale_encode_png_straight(&slice_img, limit).map_err(|e| (1, e))?
            }
            None => {
                let b = png::encode_png_straight(&slice_img).map_err(|e| (1, e))?;
                (b, slice_img.width(), slice_img.height())
            }
        };

        let page_origin = resolved
            .origin
            .map(|[ox, oy]| [ox, oy.saturating_add(y as i32)]);
        let page_source = format!("page {index} of {}", resolved.label);

        let (page_id, path) = match &validated_dir {
            Some(dir) => {
                let file = dir.join(format!("page-{index:03}.png"));
                let p = history::write_explicit_png(&file, &bytes).map_err(|e| (1, e))?;
                (None, p)
            }
            None => {
                let write_params = agent::WriteParams {
                    width: out_w,
                    height: out_h,
                    scale: resolved.scale,
                    origin: page_origin,
                    source: &page_source,
                    source_id: None,
                    png_bytes: &bytes,
                };
                let item_bytes = (bytes.len() as u64)
                    .saturating_add(agent::sidecar_json_len(now_ticks, &write_params));
                let next_bytes = protected_bytes.saturating_add(item_bytes);
                if next_bytes > max_bytes {
                    for id in &written_batch_ids {
                        agent::remove_item_files(agent_dir, id);
                    }
                    let msg = if is_mcp {
                        format!(
                            "Pages output exceeds the Agent Store size limit ({max_bytes} bytes). Use a larger max_height or smaller max_dim in screenz_pages."
                        )
                    } else {
                        format!(
                            "Pages output exceeds the Agent Store size limit ({max_bytes} bytes). Use --out-dir <dir> instead."
                        )
                    };
                    return Err((2, msg));
                }
                let prot_refs: Vec<&str> = protected_ids.iter().map(String::as_str).collect();
                let entry = agent::write_agent_item_protected_at(
                    agent_dir,
                    now_ticks,
                    max_items,
                    max_bytes,
                    &prot_refs,
                    &write_params,
                )
                .map_err(|e| {
                    for id in &written_batch_ids {
                        agent::remove_item_files(agent_dir, id);
                    }
                    (1, e)
                })?;
                protected_bytes = protected_bytes.saturating_add(entry.total_bytes);
                protected_ids.push(entry.meta.id.clone());
                written_batch_ids.push(entry.meta.id.clone());
                (Some(entry.meta.id), entry.path)
            }
        };

        let size_bytes = bytes.len();
        let is_inline = inline_max_images > 0
            && inline_max_total_bytes > 0
            && kept_inline < inline_max_images
            && kept_inline_bytes.saturating_add(size_bytes) <= inline_max_total_bytes;
        let kept = if is_inline {
            kept_inline += 1;
            kept_inline_bytes = kept_inline_bytes.saturating_add(size_bytes);
            Some(bytes)
        } else {
            None
        };
        let out_label = match &page_id {
            Some(pid) => format!("page {index} ({pid})"),
            None => format!("page {index}"),
        };
        outputs.push(OutputPng {
            label: out_label,
            id: page_id.clone(),
            size_bytes,
            bytes: kept,
        });

        plain_paths.push(path.to_string_lossy().into_owned());
        if json_out {
            let mut page_json = format!("{{\"index\":{index}");
            if let Some(pid) = &page_id {
                page_json.push_str(&format!(",\"id\":{}", json::escape(pid)));
            }
            page_json.push_str(&format!(
                ",\"path\":{},\"y\":{y},\"width\":{out_w},\"height\":{out_h}",
                json::escape(&path.to_string_lossy()),
            ));
            if is_mcp {
                page_json.push_str(&format!(",\"inline\":{is_inline}"));
            }
            page_json.push('}');
            json_pages.push(page_json);
        }
    }

    if !json_out {
        return Ok((plain_paths.join("\n"), outputs));
    }
    let edited_field = if resolved.edited {
        ",\"edited\":true"
    } else {
        ""
    };
    let masked_label = crate::mask_secret_text(&resolved.label);
    Ok((
        format!(
            "{{\"source\":{},\"width\":{src_w},\"height\":{src_h}{edited_field},\"pages\":[{}]}}",
            json::escape(&masked_label),
            json_pages.join(","),
        ),
        outputs,
    ))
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
                "screenz-cli-ops-test-{}-{}",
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

    fn make_quadrant_image(w: u32, h: u32) -> Bgra8Image {
        let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
        let stride = img.stride();
        for y in 0..h {
            let row = &mut img.pixels_mut()[(y * stride) as usize..];
            for x in 0..w {
                let off = (x * 4) as usize;
                let b = ((x * 255) / w.max(1)) as u8;
                let g = ((y * 255) / h.max(1)) as u8;
                let r = if x < w / 2 && y < h / 2 {
                    10
                } else if x >= w / 2 && y < h / 2 {
                    80
                } else if x < w / 2 {
                    160
                } else {
                    240
                };
                row[off..off + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        img
    }

    #[test]
    fn box_parsing_and_resolve_units_rounding_pad_and_clamping() {
        assert!(BoxSpec::parse("top=0.5,left=0.1,bottom=0.5,right=0.9").is_err());
        assert!(BoxSpec::parse("top=0.6,left=0.1,bottom=0.2,right=0.9").is_err());
        assert!(BoxSpec::parse("top=0.1,left=0.8,bottom=0.5,right=0.8").is_err());
        assert!(BoxSpec::parse("top=0.1,left=0.8,bottom=0.5,right=0.2").is_err());
        assert!(BoxSpec::parse("top=0.1,left=0.2,bottom=0.5").is_err());

        // Out-of-range unit coordinates (< 0.0 or > 1.0) must be rejected.
        let bad_unit_hi = BoxSpec::parse("top=0,left=0,bottom=500,right=500").unwrap();
        assert!(resolve_box(bad_unit_hi, 1000, 1000, Units::Unit, None).is_err());
        let bad_unit_lo = BoxSpec::parse("top=-0.1,left=0.1,bottom=0.5,right=0.5").unwrap();
        assert!(resolve_box(bad_unit_lo, 1000, 1000, Units::Unit, None).is_err());

        // Out-of-range permille coordinates (< 0 or > 1000) must be rejected.
        let bad_perm_hi = BoxSpec::parse("top=0,left=0,bottom=1200,right=500").unwrap();
        assert!(resolve_box(bad_perm_hi, 1000, 1000, Units::Permille, None).is_err());
        let bad_perm_lo = BoxSpec::parse("top=0,left=-5,bottom=500,right=500").unwrap();
        assert!(resolve_box(bad_perm_lo, 1000, 1000, Units::Permille, None).is_err());

        // Extreme px coordinates with percentage padding must never overflow or panic.
        let extreme = BoxSpec::parse("top=-1e300,left=-1e300,bottom=1e300,right=1e300").unwrap();
        let clamped =
            resolve_box(extreme, 1920, 1080, Units::Px, Some(PadSpec::Percent(5.0))).unwrap();
        assert_eq!(
            clamped,
            CropRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );

        // Outward rounding: 0.1005 * 1000 = 100.5 -> floor 100; 0.2001 * 1000 = 200.1 -> ceil 201.
        let b = BoxSpec::parse("top=0.1005,left=0.1005,bottom=0.2001,right=0.2001").unwrap();
        let r = resolve_box(b, 1000, 1000, Units::Unit, None).unwrap();
        assert_eq!(
            r,
            CropRect {
                x: 100,
                y: 100,
                width: 101,
                height: 101
            }
        );

        // Permille units with px pad and clamping at image boundary.
        let b2 = BoxSpec::parse("left=900,top=950,right=1000,bottom=1000").unwrap();
        let r2 = resolve_box(b2, 1000, 500, Units::Permille, Some(PadSpec::Px(30))).unwrap();
        assert_eq!(
            r2,
            CropRect {
                x: 870,
                y: 445,
                width: 130,
                height: 55
            }
        );

        // Px units with percent pad (10% of 100x200 -> 10px x, 20px y).
        let b3 = BoxSpec::parse("left=100,top=100,right=200,bottom=300").unwrap();
        let r3 = resolve_box(b3, 1000, 1000, Units::Px, Some(PadSpec::Percent(10.0))).unwrap();
        assert_eq!(
            r3,
            CropRect {
                x: 90,
                y: 80,
                width: 120,
                height: 240
            }
        );
    }

    #[test]
    fn non_agent_dir_sidecars_and_unrelated_json_files_are_never_touched_or_deleted() {
        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let proj_dir = tmp.0.join("project");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&proj_dir).unwrap();
        let t0 = 134_116_992_000_000_000u64;

        let img = make_quadrant_image(120, 80);
        let png_bytes = png::encode_png(&img, false).unwrap();
        let shot_png = proj_dir.join("shot.png");
        fs::write(&shot_png, &png_bytes).unwrap();

        // Place unrelated project JSON files AND a crafted sidecar with source_id next to shot.png.
        let pkg_json = proj_dir.join("package.json");
        let tsconfig_json = proj_dir.join("tsconfig.json");
        let crafted_sidecar = proj_dir.join("shot.json");
        let pkg_body = r#"{"name":"my-app","version":"1.0.0"}"#;
        let ts_body = r#"{"compilerOptions":{"strict":true}}"#;
        let crafted_body = r#"{"id":"shot","origin":[0,0],"width":120,"height":80,"scale":1.0,"source":"fake","time":"2026-01-01T00:00:00Z","expires":"2026-01-02T00:00:00Z","source_id":"agent-134116992000000000-120x80"}"#;
        fs::write(&pkg_json, pkg_body).unwrap();
        fs::write(&tsconfig_json, ts_body).unwrap();
        fs::write(&crafted_sidecar, crafted_body).unwrap();

        // Both crop and pages must process shot.png directly and NEVER touch or delete any JSON
        // file in proj_dir.
        let box_spec = BoxSpec::parse("top=0.0,left=0.0,bottom=0.5,right=0.5").unwrap();
        let crop_res = execute_crop(
            &shot_png.to_string_lossy(),
            &[box_spec],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0,
        )
        .unwrap();
        let crop_obj = json::parse(&crop_res).unwrap();
        assert_eq!(crop_obj.as_object().unwrap()["width"].as_u32(), Some(60));
        assert_eq!(crop_obj.as_object().unwrap()["height"].as_u32(), Some(40));

        let pages_res = execute_pages(
            &shot_png.to_string_lossy(),
            40,
            0,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0,
        )
        .unwrap();
        let pages_obj = json::parse(&pages_res).unwrap();
        assert_eq!(
            pages_obj.as_object().unwrap()["pages"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        assert_eq!(fs::read_to_string(&pkg_json).unwrap(), pkg_body);
        assert_eq!(fs::read_to_string(&tsconfig_json).unwrap(), ts_body);
        assert_eq!(fs::read_to_string(&crafted_sidecar).unwrap(), crafted_body);
    }

    #[test]
    fn max_dim_saves_full_res_and_crop_always_crops_full_res_and_never_writes_history() {
        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let history_dir = tmp.0.join("history");
        let t0 = 134_116_992_000_000_000u64;

        let full = make_quadrant_image(800, 400);
        let saved = save_capture_outputs(
            &full,
            false,
            1.5,
            Some([100, 50]),
            "Sample App",
            None,
            Some(200),
            &agent_dir,
            t0,
        )
        .unwrap();

        assert_eq!((saved.width, saved.height), (200, 100));
        assert_eq!(saved.source_width, Some(800));
        assert_eq!(saved.source_height, Some(400));
        let source_id = saved.source_id.clone().unwrap();
        let overview_id = saved.id.clone().unwrap();
        assert_ne!(source_id, overview_id);
        assert!(saved.expires.is_some());

        // Crop using source_id (bottom-right quadrant: 0.5..1.0, 0.5..1.0 -> full-res 400x200).
        let box_br = BoxSpec::parse("top=0.5,left=0.5,bottom=1.0,right=1.0").unwrap();
        let out_json = execute_crop(
            &source_id,
            &[box_br],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + 10_000_000,
        )
        .unwrap();
        let parsed = json::parse(&out_json).unwrap();
        let obj = parsed.as_object().unwrap();
        assert_eq!(obj["width"].as_u32(), Some(400));
        assert_eq!(obj["height"].as_u32(), Some(200));
        assert_eq!(obj["x"].as_u32(), Some(400));
        assert_eq!(obj["y"].as_u32(), Some(200));
        assert_eq!(obj["origin"].as_array().unwrap()[0].as_i32(), Some(500));
        assert_eq!(obj["origin"].as_array().unwrap()[1].as_i32(), Some(250));
        let crop_path = PathBuf::from(obj["path"].as_str().unwrap());
        let decoded = load_png_image_strict(&crop_path).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (400, 200));
        assert_eq!(decoded.row(10)[10 * 4 + 2], 240);

        // Even if caller passes the overview ID (or overview file path inside agent_dir),
        // crop MUST still resolve to and crop the full-resolution source capture.
        let ov_crop_json = execute_crop(
            &overview_id,
            &[box_br],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + 20_000_000,
        )
        .unwrap();
        let ov_obj = json::parse(&ov_crop_json).unwrap();
        assert_eq!(ov_obj.as_object().unwrap()["width"].as_u32(), Some(400));
        assert_eq!(ov_obj.as_object().unwrap()["height"].as_u32(), Some(200));

        let ov_path_crop_json = execute_crop(
            &saved.path.to_string_lossy(),
            &[box_br],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + 25_000_000,
        )
        .unwrap();
        let ov_path_obj = json::parse(&ov_path_crop_json).unwrap();
        assert_eq!(
            ov_path_obj.as_object().unwrap()["width"].as_u32(),
            Some(400)
        );
        assert_eq!(
            ov_path_obj.as_object().unwrap()["height"].as_u32(),
            Some(200)
        );

        // Multiple boxes to an explicit output directory.
        let out_dir = tmp.0.join("crops_out");
        let box_tl = BoxSpec::parse("top=0,left=0,bottom=500,right=500").unwrap();
        let multi_json = execute_crop(
            &source_id,
            &[box_tl, box_br],
            Units::Permille,
            None,
            Some(&out_dir),
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + 30_000_000,
        )
        .unwrap();
        let multi = json::parse(&multi_json).unwrap();
        let items = multi.as_object().unwrap()["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(out_dir.join("crop-1.png").exists());
        assert!(out_dir.join("crop-2.png").exists());

        // Missing ID returns exit code 3.
        let err_missing = execute_crop(
            "agent-000000000000000000-1x1",
            &[box_br],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + 30_000_000,
        )
        .unwrap_err();
        assert_eq!(err_missing.0, 3);

        // Expired ID (>24h later) returns exit code 3.
        let err_expired = execute_crop(
            &source_id,
            &[box_br],
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            Some(&history_dir),
            t0 + agent::AGENT_TTL_TICKS + 10_000_000,
        )
        .unwrap_err();
        assert_eq!(err_expired.0, 3);

        // User History directory must NEVER have been created or touched.
        assert!(!history_dir.exists());
    }

    #[test]
    fn pages_and_multi_box_reject_over_cap_and_preserve_source_and_all_batch_outputs() {
        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let t0 = 134_116_992_000_000_000u64;

        let tall = make_quadrant_image(60, 205);
        let tall_png = png::encode_png(&tall, false).unwrap();
        let src_entry = agent::write_agent_item_at(
            &agent_dir,
            t0,
            agent::AGENT_MAX_ITEMS,
            agent::AGENT_MAX_BYTES,
            &agent::WriteParams {
                width: 60,
                height: 205,
                scale: Some(1.0),
                origin: Some([0, 0]),
                source: "tall",
                source_id: None,
                png_bytes: &tall_png,
            },
        )
        .unwrap();

        // > 200 pages into Agent Store must fail upfront with exit code 2 advising --out-dir.
        let err = execute_pages(
            &src_entry.meta.id,
            1,
            0,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0 + 10_000_000,
        )
        .unwrap_err();
        assert_eq!(err.0, 2);
        assert!(err.1.contains("--out-dir"), "unexpected error: {}", err.1);
        assert!(src_entry.path.exists(), "source must remain untouched");

        // > 200 boxes into Agent Store must fail upfront with exit code 2 advising --out.
        let many_boxes = vec![BoxSpec::parse("top=0,left=0,bottom=0.5,right=0.5").unwrap(); 201];
        let crop_err = execute_crop(
            &src_entry.meta.id,
            &many_boxes,
            Units::Unit,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0 + 10_000_000,
        )
        .unwrap_err();
        assert_eq!(crop_err.0, 2);
        assert!(
            crop_err.1.contains("--out"),
            "unexpected error: {}",
            crop_err.1
        );

        // A multi-page batch within cap must preserve both the source AND every output page
        // even when older unrelated items get evicted.
        let ok_pages = execute_pages_with_limits(
            &src_entry.meta.id,
            50,
            0,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0 + 20_000_000,
            10,
            agent::AGENT_MAX_BYTES,
        )
        .unwrap();
        let parsed = json::parse(&ok_pages).unwrap();
        let pages = parsed.as_object().unwrap()["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 5);
        assert!(
            src_entry.path.exists(),
            "source capture must not be evicted"
        );
        for p in pages {
            let path = Path::new(p.as_object().unwrap()["path"].as_str().unwrap());
            assert!(path.exists(), "batch page missing: {}", path.display());
        }

        // Batch exceeding byte cap must fail cleanly with exit code 2 instead of silently evicting
        // earlier pages in the same batch.
        let tiny_cap_err = execute_pages_with_limits(
            &src_entry.meta.id,
            50,
            0,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0 + 30_000_000,
            10,
            src_entry.total_bytes + 10,
        )
        .unwrap_err();
        assert_eq!(tiny_cap_err.0, 2);
        assert!(tiny_cap_err.1.contains("--out-dir"));
        assert!(src_entry.path.exists());

        // Byte cap must also count sidecar JSON bytes (PNG fits alone, but PNG + sidecar exceeds cap).
        let single_crop = png::crop_bgra(&tall, 0, 0, 60, 50).unwrap();
        let single_png = png::encode_png_straight(&single_crop).unwrap();
        let png_only_cap = src_entry.total_bytes + single_png.len() as u64;
        let sidecar_cap_err = execute_crop_with_limits(
            &src_entry.meta.id,
            &[BoxSpec::parse("top=0,left=0,bottom=50,right=60").unwrap()],
            Units::Px,
            None,
            None,
            true,
            &agent_dir,
            None,
            t0 + 40_000_000,
            10,
            png_only_cap,
        )
        .unwrap_err();
        assert_eq!(sidecar_cap_err.0, 2);
        assert!(sidecar_cap_err.1.contains("--out"));
        assert!(src_entry.path.exists());
    }

    #[test]
    fn pages_slices_tall_image_with_overlap_and_optional_max_dim() {
        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let out_dir = tmp.0.join("pages_out");
        let t0 = 134_116_992_000_000_000u64;

        let mut tall = Bgra8Image::new_zeroed(400, 3500).unwrap();
        let stride = tall.stride();
        for y in 0..3500u32 {
            let row = &mut tall.pixels_mut()[(y * stride) as usize..];
            for x in 0..400u32 {
                let off = (x * 4) as usize;
                row[off..off + 4].copy_from_slice(&[(y % 251) as u8, (y / 251) as u8, 128, 255]);
            }
        }
        let tall_png = png::encode_png(&tall, false).unwrap();
        let src_path = tmp.0.join("tall.png");
        fs::write(&src_path, &tall_png).unwrap();

        let out_json = execute_pages(
            &src_path.to_string_lossy(),
            1600,
            80,
            None,
            Some(&out_dir),
            true,
            &agent_dir,
            None,
            t0,
        )
        .unwrap();
        let parsed = json::parse(&out_json).unwrap();
        let obj = parsed.as_object().unwrap();
        assert_eq!(obj["width"].as_u32(), Some(400));
        assert_eq!(obj["height"].as_u32(), Some(3500));
        let pages = obj["pages"].as_array().unwrap();
        // Step = 1600 - 80 = 1520 -> y=0 (h=1600), y=1520 (h=1600), y=3040 (h=460).
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].as_object().unwrap()["index"].as_u32(), Some(1));
        assert_eq!(pages[0].as_object().unwrap()["y"].as_u32(), Some(0));
        assert_eq!(pages[0].as_object().unwrap()["height"].as_u32(), Some(1600));
        assert_eq!(pages[1].as_object().unwrap()["index"].as_u32(), Some(2));
        assert_eq!(pages[1].as_object().unwrap()["y"].as_u32(), Some(1520));
        assert_eq!(pages[1].as_object().unwrap()["height"].as_u32(), Some(1600));
        assert_eq!(pages[2].as_object().unwrap()["index"].as_u32(), Some(3));
        assert_eq!(pages[2].as_object().unwrap()["y"].as_u32(), Some(3040));
        assert_eq!(pages[2].as_object().unwrap()["height"].as_u32(), Some(460));

        // Verify overlap pixel content matches between page 1 row 1520 and page 2 row 0.
        let p1 = load_png_image_strict(Path::new(
            pages[0].as_object().unwrap()["path"].as_str().unwrap(),
        ))
        .unwrap();
        let p2 = load_png_image_strict(Path::new(
            pages[1].as_object().unwrap()["path"].as_str().unwrap(),
        ))
        .unwrap();
        assert_eq!(&p1.row(1520)[0..4], &p2.row(0)[0..4]);

        // With --max-dim 800, each page max side is <= 800.
        let scaled_json = execute_pages(
            &src_path.to_string_lossy(),
            1600,
            80,
            Some(800),
            None,
            true,
            &agent_dir,
            None,
            t0 + 10_000_000,
        )
        .unwrap();
        let scaled_pages = json::parse(&scaled_json).unwrap().as_object().unwrap()["pages"]
            .as_array()
            .unwrap()
            .to_vec();
        assert_eq!(scaled_pages.len(), 3);
        assert_eq!(
            scaled_pages[0].as_object().unwrap()["width"].as_u32(),
            Some(200)
        );
        assert_eq!(
            scaled_pages[0].as_object().unwrap()["height"].as_u32(),
            Some(800)
        );
        // Page 3 (400x460) is already <= 800 on both sides -> not upscaled.
        assert_eq!(
            scaled_pages[2].as_object().unwrap()["width"].as_u32(),
            Some(400)
        );
        assert_eq!(
            scaled_pages[2].as_object().unwrap()["height"].as_u32(),
            Some(460)
        );
    }

    #[test]
    fn mcp_cap_errors_use_mcp_wording_not_cli_flags_and_pages_emit_id_and_inline() {
        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let t0 = 134_116_992_000_000_000u64;

        let tall = make_quadrant_image(60, 210);
        let tall_png = png::encode_png(&tall, false).unwrap();
        let src_entry = agent::write_agent_item_at(
            &agent_dir,
            t0,
            agent::AGENT_MAX_ITEMS,
            agent::AGENT_MAX_BYTES,
            &agent::WriteParams {
                width: 60,
                height: 210,
                scale: Some(1.0),
                origin: Some([0, 0]),
                source: "tall",
                source_id: None,
                png_bytes: &tall_png,
            },
        )
        .unwrap();
        let resolved = ResolvedInput {
            path: src_entry.path.clone(),
            label: src_entry.meta.id.clone(),
            source_id: Some(src_entry.meta.id.clone()),
            scale: Some(1.0),
            origin: Some([0, 0]),
            strict: true,
            edited: false,
            preloaded_png: None,
        };

        // MCP pages count cap error must NOT mention --out-dir.
        let p_count_err = execute_pages_for_mcp_with_limits(
            &resolved,
            1,
            0,
            None,
            &agent_dir,
            t0 + 1,
            5,
            agent::AGENT_MAX_BYTES,
            4,
            700 * 1024,
        )
        .unwrap_err();
        assert!(!p_count_err.1.contains("--out-dir"));
        assert!(p_count_err.1.contains("screenz_pages"));

        // MCP pages byte cap error must NOT mention --out-dir.
        let p_byte_err = execute_pages_for_mcp_with_limits(
            &resolved,
            70,
            0,
            None,
            &agent_dir,
            t0 + 2,
            20,
            src_entry.total_bytes + 10,
            4,
            700 * 1024,
        )
        .unwrap_err();
        assert!(!p_byte_err.1.contains("--out-dir"));
        assert!(p_byte_err.1.contains("screenz_pages"));

        // MCP crop count cap error must NOT mention --out.
        let boxes = vec![BoxSpec::parse("top=0,left=0,bottom=0.5,right=0.5").unwrap(); 6];
        let c_count_err = execute_crop_for_mcp_with_limits(
            &resolved,
            &boxes,
            Units::Unit,
            None,
            &agent_dir,
            t0 + 3,
            5,
            agent::AGENT_MAX_BYTES,
            4,
            700 * 1024,
        )
        .unwrap_err();
        assert!(!c_count_err.1.contains("--out"));
        assert!(c_count_err.1.contains("screenz_crop"));

        // MCP crop byte cap error must NOT mention --out.
        let c_byte_err = execute_crop_for_mcp_with_limits(
            &resolved,
            &boxes[..1],
            Units::Unit,
            None,
            &agent_dir,
            t0 + 4,
            20,
            src_entry.total_bytes + 10,
            4,
            700 * 1024,
        )
        .unwrap_err();
        assert!(!c_byte_err.1.contains("--out"));
        assert!(c_byte_err.1.contains("screenz_crop"));

        // MCP pages emits `id` and `inline` on every page item; with 6 pages only first 4 inline.
        let (json_text, outputs) =
            execute_pages_for_mcp(&resolved, 35, 0, None, &agent_dir, t0 + 5, 4, 700 * 1024)
                .unwrap();
        let parsed = json::parse(&json_text).unwrap();
        let pages = parsed.as_object().unwrap()["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 6);
        assert_eq!(outputs.len(), 6);
        for (i, page) in pages.iter().enumerate() {
            let po = page.as_object().unwrap();
            let pid = po["id"].as_str().expect("every MCP page must have an id");
            assert!(agent::is_canonical_agent_id(pid));
            let expected_inline = i < 4;
            assert_eq!(
                po.get("inline"),
                Some(&json::Value::Bool(expected_inline)),
                "page {} inline flag mismatch",
                i + 1
            );
            assert_eq!(outputs[i].bytes.is_some(), expected_inline);
            assert_eq!(outputs[i].id.as_deref(), Some(pid));
        }
    }

    #[test]
    fn cli_crop_and_pages_succeed_on_symlink_junction_and_open_for_writing_user_png() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let tmp = TempDir::new();
        let agent_dir = tmp.0.join("agent");
        let real_dir = tmp.0.join("real");
        let junc_dir = tmp.0.join("junc");
        let out_dir = tmp.0.join("out");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&real_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        let t0 = 134_116_992_000_000_000u64;

        let img = make_quadrant_image(80, 120);
        let png_bytes = png::encode_png(&img, false).unwrap();
        let real_png = real_dir.join("shot.png");
        fs::write(&real_png, &png_bytes).unwrap();
        let box_spec = BoxSpec::parse("top=0.0,left=0.0,bottom=0.5,right=0.5").unwrap();

        // (a1) File symlink (when permitted without elevation on this host).
        let sym_png = tmp.0.join("shot_symlink.png");
        if std::os::windows::fs::symlink_file(&real_png, &sym_png).is_ok() {
            let sym_out = out_dir.join("from_symlink.png");
            let crop_res = execute_crop(
                &sym_png.to_string_lossy(),
                &[box_spec],
                Units::Unit,
                None,
                Some(&sym_out),
                true,
                &agent_dir,
                None,
                t0,
            )
            .expect("non-MCP crop on file symlink must succeed");
            let crop_obj = json::parse(&crop_res).unwrap();
            assert_eq!(crop_obj.as_object().unwrap()["width"].as_u32(), Some(40));
            assert_eq!(crop_obj.as_object().unwrap()["height"].as_u32(), Some(60));

            let pages_dir = out_dir.join("pages_sym");
            let pages_res = execute_pages(
                &sym_png.to_string_lossy(),
                60,
                0,
                None,
                Some(&pages_dir),
                true,
                &agent_dir,
                None,
                t0 + 1,
            )
            .expect("non-MCP pages on file symlink must succeed");
            let pages_obj = json::parse(&pages_res).unwrap();
            assert_eq!(
                pages_obj.as_object().unwrap()["pages"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
            let _ = fs::remove_file(&sym_png);
        }

        // (a2) Directory junction in the input path (always works without elevation).
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc_dir.to_string_lossy(),
                &real_dir.to_string_lossy(),
            ])
            .output()
            .expect("run mklink /J");
        assert!(mk.status.success(), "mklink /J failed: {mk:?}");
        let via_junc = junc_dir.join("shot.png");
        let junc_out = out_dir.join("from_junction.png");
        let junc_crop = execute_crop(
            &via_junc.to_string_lossy(),
            &[box_spec],
            Units::Unit,
            None,
            Some(&junc_out),
            true,
            &agent_dir,
            None,
            t0 + 2,
        )
        .expect("non-MCP crop via directory junction must succeed");
        let junc_crop_obj = json::parse(&junc_crop).unwrap();
        assert_eq!(
            junc_crop_obj.as_object().unwrap()["width"].as_u32(),
            Some(40)
        );

        let pages_junc_dir = out_dir.join("pages_junc");
        let junc_pages = execute_pages(
            &via_junc.to_string_lossy(),
            60,
            0,
            None,
            Some(&pages_junc_dir),
            true,
            &agent_dir,
            None,
            t0 + 3,
        )
        .expect("non-MCP pages via directory junction must succeed");
        let junc_pages_obj = json::parse(&junc_pages).unwrap();
        assert_eq!(
            junc_pages_obj.as_object().unwrap()["pages"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let _ = fs::remove_dir(&junc_dir);

        // (b) PNG held open for writing by another handle (FILE_SHARE_READ | FILE_SHARE_WRITE).
        let writer_handle = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .open(&real_png)
            .unwrap();
        let writer_out = out_dir.join("from_open_writer.png");
        let writer_crop = execute_crop(
            &real_png.to_string_lossy(),
            &[box_spec],
            Units::Unit,
            None,
            Some(&writer_out),
            true,
            &agent_dir,
            None,
            t0 + 4,
        )
        .expect("non-MCP crop on PNG held open for writing must succeed");
        let writer_obj = json::parse(&writer_crop).unwrap();
        assert_eq!(writer_obj.as_object().unwrap()["width"].as_u32(), Some(40));
        assert_eq!(writer_obj.as_object().unwrap()["height"].as_u32(), Some(60));
        drop(writer_handle);
    }

    #[test]
    fn cli_crop_and_pages_enforce_history_edits_on_uppercase_8_3_dot_ads_symlink_and_thumb() {
        use screenz_core::history_edits::{
            CaptureKey, MARKS_MAGIC, fnv1a_64, insert_png_marks_chunk, sha256,
        };
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        let tmp = TempDir::new();
        let history_dir = tmp.0.join("history");
        let agent_dir = tmp.0.join("agent");
        let out_dir = tmp.0.join("out");
        let outside_dir = tmp.0.join("outside");
        fs::create_dir_all(&history_dir).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let make_img_with_block = |w: u32, h: u32, block_bgra: [u8; 4]| -> Vec<u8> {
            let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
            let stride = img.stride() as usize;
            let data = img.pixels_mut();
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let px = if (8..28).contains(&x) && (8..28).contains(&y) {
                        block_bgra
                    } else {
                        [220, 40, 20, 255]
                    };
                    let off = y * stride + x * 4;
                    data[off..off + 4].copy_from_slice(&px);
                }
            }
            png::encode_png_straight(&img).unwrap()
        };

        let has_red_pixel = |png_bytes: &[u8]| -> bool {
            let img = png::decode_png_bgra(png_bytes).unwrap();
            let stride = img.stride() as usize;
            let data = img.pixels();
            for y in 0..img.height() as usize {
                for x in 0..img.width() as usize {
                    let off = y * stride + x * 4;
                    if data[off + 2] > 200 && data[off + 1] < 30 && data[off] < 30 {
                        return true;
                    }
                }
            }
            false
        };

        let key = CaptureKey {
            ticks: 133_870_000_000_000_000,
            width: 48,
            height: 64,
        };
        let orig_png = make_img_with_block(48, 64, [0, 0, 255, 255]); // bright red secret
        assert!(has_red_pixel(&orig_png));
        let orig_path = history_dir.join(key.original_name());
        fs::write(&orig_path, &orig_png).unwrap();

        // Also write a .thumb.png containing the red block (simulating stale/unredacted thumb).
        let thumb_path = history_dir.join(key.original_name().replace(".png", ".thumb.png"));
        fs::write(&thumb_path, &orig_png).unwrap();

        // Write blur mark + matching bound flat PNG (grey block, no red pixels).
        let mut marks = MARKS_MAGIC.to_vec();
        marks.extend(key.ticks.to_le_bytes());
        marks.extend(0u64.to_le_bytes());
        marks.extend(key.width.to_le_bytes());
        marks.extend(key.height.to_le_bytes());
        marks.extend(1u32.to_le_bytes());
        marks.extend([5u8, 0, 1]);
        for n in [8i32, 8, 28, 28, 0] {
            marks.extend(n.to_le_bytes());
        }
        marks.extend(fnv1a_64(&marks).to_le_bytes());
        fs::write(history_dir.join(key.marks_name()), &marks).unwrap();

        let flat_raw = make_img_with_block(48, 64, [128, 128, 128, 255]);
        assert!(!has_red_pixel(&flat_raw));
        let flat_bound = insert_png_marks_chunk(&flat_raw, &sha256(&marks)).unwrap();
        fs::write(history_dir.join(key.flat_name()), &flat_bound).unwrap();

        let check_no_red_crop_and_pages = |label: &str, input: &str, must_refuse: bool| {
            let crop_out = out_dir.join(format!("crop-{label}.png"));
            let crop_res = execute_crop(
                input,
                &[BoxSpec {
                    top: 0.0,
                    left: 0.0,
                    bottom: 1.0,
                    right: 1.0,
                }],
                Units::Unit,
                None,
                Some(&crop_out),
                true,
                &agent_dir,
                Some(&history_dir),
                key.ticks + 100,
            );
            if must_refuse {
                assert!(crop_res.is_err(), "{label}: crop must refuse {input}");
                assert!(!crop_out.exists(), "{label}: refused crop wrote output");
            } else {
                let j = crop_res
                    .unwrap_or_else(|e| panic!("{label}: crop must succeed on {input}, got {e:?}"));
                assert!(
                    j.contains("\"edited\":true"),
                    "{label}: expected edited=true"
                );
                let bytes = fs::read(&crop_out).unwrap();
                assert!(!has_red_pixel(&bytes), "{label}: crop leaked red pixel");
            }

            let pages_sub = out_dir.join(format!("pages-{label}"));
            fs::create_dir_all(&pages_sub).unwrap();
            let pages_res = execute_pages(
                input,
                32,
                0,
                None,
                Some(&pages_sub),
                true,
                &agent_dir,
                Some(&history_dir),
                key.ticks + 101,
            );
            if must_refuse {
                assert!(pages_res.is_err(), "{label}: pages must refuse {input}");
            } else {
                let j = pages_res.unwrap_or_else(|e| {
                    panic!("{label}: pages must succeed on {input}, got {e:?}")
                });
                assert!(
                    j.contains("\"edited\":true"),
                    "{label}: expected edited=true"
                );
                for name in ["page-001.png", "page-002.png"] {
                    let bytes = fs::read(pages_sub.join(name)).unwrap();
                    assert!(!has_red_pixel(&bytes), "{label}: {name} leaked red pixel");
                }
            }
        };

        let orig_str = orig_path.to_string_lossy().into_owned();

        // 1. Upper-case spelling -> serves flat pixels (never red).
        check_no_red_crop_and_pages("upper", &orig_str.to_uppercase(), false);

        // 2. Trailing dot -> serves flat pixels or refuses (never red).
        check_no_red_crop_and_pages("trailing-dot", &format!("{orig_str}."), false);

        // 3. ::$DATA alternate data stream -> refused (never red).
        check_no_red_crop_and_pages("ads-data", &format!("{orig_str}::$DATA"), true);

        // 4. .thumb.png inside History -> refused (never red).
        check_no_red_crop_and_pages("thumb", &thumb_path.to_string_lossy(), true);

        // 5. .marks inside History -> refused.
        check_no_red_crop_and_pages(
            "marks",
            &history_dir.join(key.marks_name()).to_string_lossy(),
            true,
        );

        // 6. 8.3 short name (skip explicitly if short names are disabled on this volume).
        let wide: Vec<u16> = orig_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut short_buf = vec![0u16; 512];
        let short_len = unsafe {
            GetShortPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut short_buf))
        } as usize;
        if short_len > 0 && short_len < short_buf.len() {
            let short_path = OsString::from_wide(&short_buf[..short_len])
                .to_string_lossy()
                .into_owned();
            if !short_path.eq_ignore_ascii_case(&orig_str) {
                check_no_red_crop_and_pages("short-8-3", &short_path, false);
            } else {
                eprintln!(
                    "SKIP 8.3 short-name subcase: 8.3 name generation is disabled on this volume"
                );
            }
        } else {
            eprintln!("SKIP 8.3 short-name subcase: GetShortPathNameW unavailable");
        }

        // 7. Symbolic link from outside folder -> serves flat pixels (skip explicitly if no privilege).
        let link_path = outside_dir.join("outside-link.png");
        match std::os::windows::fs::symlink_file(&orig_path, &link_path) {
            Ok(()) => {
                check_no_red_crop_and_pages("symlink", &link_path.to_string_lossy(), false);
            }
            Err(e) => {
                eprintln!("SKIP symlink subcase: cannot create file symlink ({e})");
            }
        }
    }

    #[test]
    fn cli_crop_and_pages_enforce_sibling_marks_outside_history_dir_and_via_localhost_share() {
        use screenz_core::history_edits::{
            CaptureKey, EDITS_NOT_READY_CODE, MARKS_MAGIC, fnv1a_64, insert_png_marks_chunk, sha256,
        };

        let tmp = TempDir::new();
        let other_history_dir = tmp.0.join("other-history");
        let capture_dir = tmp.0.join("unmatched-folder");
        let agent_dir = tmp.0.join("agent");
        let out_dir = tmp.0.join("out");
        fs::create_dir_all(&other_history_dir).unwrap();
        fs::create_dir_all(&capture_dir).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let make_img_with_block = |w: u32, h: u32, block_bgra: [u8; 4]| -> Vec<u8> {
            let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
            let stride = img.stride() as usize;
            let data = img.pixels_mut();
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let px = if (8..28).contains(&x) && (8..28).contains(&y) {
                        block_bgra
                    } else {
                        [220, 40, 20, 255]
                    };
                    let off = y * stride + x * 4;
                    data[off..off + 4].copy_from_slice(&px);
                }
            }
            png::encode_png_straight(&img).unwrap()
        };

        let has_red_pixel = |png_bytes: &[u8]| -> bool {
            let img = png::decode_png_bgra(png_bytes).unwrap();
            let stride = img.stride() as usize;
            let data = img.pixels();
            for y in 0..img.height() as usize {
                for x in 0..img.width() as usize {
                    let off = y * stride + x * 4;
                    if data[off + 2] > 200 && data[off + 1] < 30 && data[off] < 30 {
                        return true;
                    }
                }
            }
            false
        };

        let make_blur_marks = |k: CaptureKey, x2: i32| -> Vec<u8> {
            let mut marks = MARKS_MAGIC.to_vec();
            marks.extend(k.ticks.to_le_bytes());
            marks.extend(0u64.to_le_bytes());
            marks.extend(k.width.to_le_bytes());
            marks.extend(k.height.to_le_bytes());
            marks.extend(1u32.to_le_bytes());
            marks.extend([5u8, 0, 1]);
            for n in [8i32, 8, x2, 28, 0] {
                marks.extend(n.to_le_bytes());
            }
            marks.extend(fnv1a_64(&marks).to_le_bytes());
            marks
        };

        let key = CaptureKey {
            ticks: 133_880_000_000_000_001,
            width: 48,
            height: 64,
        };
        let orig_png = make_img_with_block(48, 64, [0, 0, 255, 255]); // red block
        let flat_raw = make_img_with_block(48, 64, [128, 128, 128, 255]); // grey block
        assert!(has_red_pixel(&orig_png));
        assert!(!has_red_pixel(&flat_raw));

        let marks = make_blur_marks(key, 28);
        let flat_bound = insert_png_marks_chunk(&flat_raw, &sha256(&marks)).unwrap();

        let orig_path = capture_dir.join(key.original_name());
        let flat_path = capture_dir.join(key.flat_name());
        let thumb_path = capture_dir.join(key.original_name().replace(".png", ".thumb.png"));
        let marks_path = capture_dir.join(key.marks_name());
        fs::write(&orig_path, &orig_png).unwrap();
        fs::write(&flat_path, &flat_bound).unwrap();
        fs::write(&thumb_path, &orig_png).unwrap();
        fs::write(&marks_path, &marks).unwrap();

        // Plain capture-named PNG in the same folder with NO sibling .marks file stays a plain file.
        let plain_key = CaptureKey {
            ticks: 133_880_000_000_000_002,
            width: 48,
            height: 64,
        };
        let plain_path = capture_dir.join(plain_key.original_name());
        fs::write(&plain_path, &orig_png).unwrap();

        let full_box = BoxSpec {
            top: 0.0,
            left: 0.0,
            bottom: 1.0,
            right: 1.0,
        };

        for (mode_label, hdir_opt) in [
            ("other-history", Some(other_history_dir.as_path())),
            ("no-history", None),
        ] {
            // 1. Original path -> Ok, edited=true, zero red pixels.
            for (kind, path) in [("orig", &orig_path), ("flat", &flat_path)] {
                let crop_out = out_dir.join(format!("crop-{mode_label}-{kind}.png"));
                let crop_json = execute_crop(
                    &path.to_string_lossy(),
                    &[full_box],
                    Units::Unit,
                    None,
                    Some(&crop_out),
                    true,
                    &agent_dir,
                    hdir_opt,
                    key.ticks + 10,
                )
                .unwrap_or_else(|e| panic!("{mode_label}/{kind}: crop failed: {e:?}"));
                assert!(crop_json.contains("\"edited\":true"));
                assert!(!has_red_pixel(&fs::read(&crop_out).unwrap()));

                let pages_sub = out_dir.join(format!("pages-{mode_label}-{kind}"));
                fs::create_dir_all(&pages_sub).unwrap();
                let pages_json = execute_pages(
                    &path.to_string_lossy(),
                    32,
                    0,
                    None,
                    Some(&pages_sub),
                    true,
                    &agent_dir,
                    hdir_opt,
                    key.ticks + 11,
                )
                .unwrap_or_else(|e| panic!("{mode_label}/{kind}: pages failed: {e:?}"));
                assert!(pages_json.contains("\"edited\":true"));
                for name in ["page-001.png", "page-002.png"] {
                    assert!(!has_red_pixel(&fs::read(pages_sub.join(name)).unwrap()));
                }
            }

            // 2. Thumb path -> refusal and no output file.
            let thumb_crop_out = out_dir.join(format!("crop-{mode_label}-thumb.png"));
            let thumb_crop_err = execute_crop(
                &thumb_path.to_string_lossy(),
                &[full_box],
                Units::Unit,
                None,
                Some(&thumb_crop_out),
                true,
                &agent_dir,
                hdir_opt,
                key.ticks + 12,
            )
            .expect_err("thumb path with sibling original/marks must be refused");
            assert!(thumb_crop_err.1.contains("internal Screenz History file"));
            assert!(!thumb_crop_out.exists());

            let thumb_pages_dir = out_dir.join(format!("pages-{mode_label}-thumb"));
            let thumb_pages_err = execute_pages(
                &thumb_path.to_string_lossy(),
                32,
                0,
                None,
                Some(&thumb_pages_dir),
                true,
                &agent_dir,
                hdir_opt,
                key.ticks + 13,
            )
            .expect_err("thumb path pages must be refused");
            assert!(thumb_pages_err.1.contains("internal Screenz History file"));
            assert!(
                !thumb_pages_dir.exists()
                    || fs::read_dir(&thumb_pages_dir).unwrap().next().is_none(),
                "refused thumb pages must write no output file"
            );

            // 3. Plain capture-named PNG without sibling .marks -> read as plain file (red preserved, no edited=true).
            let plain_crop_out = out_dir.join(format!("crop-{mode_label}-plain.png"));
            let plain_json = execute_crop(
                &plain_path.to_string_lossy(),
                &[full_box],
                Units::Unit,
                None,
                Some(&plain_crop_out),
                true,
                &agent_dir,
                hdir_opt,
                key.ticks + 14,
            )
            .expect("plain capture-named PNG without sibling marks must succeed");
            assert!(!plain_json.contains("\"edited\":true"));
            assert!(has_red_pixel(&fs::read(&plain_crop_out).unwrap()));
        }

        // 4. Localhost administrative share subcase (\\localhost\<drive>$\<temp path>).
        //    Skip with printed reason only if opening the share fails with access denied or share not found.
        let mut share_subcase_ran = false;
        let mut share_skip_reason: Option<String> = None;
        let orig_str = orig_path.to_string_lossy().into_owned();
        let bytes = orig_str.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let make_unc = |p: &Path| -> String {
                let s = p.to_string_lossy();
                format!(r"\\localhost\{drive}$\{}", &s[3..])
            };
            let unc_orig = make_unc(&orig_path);
            let unc_thumb = make_unc(&thumb_path);
            match fs::File::open(&unc_orig) {
                Ok(f) => {
                    drop(f);
                    let unc_crop_out = out_dir.join("crop-unc-orig.png");
                    let unc_json = execute_crop(
                        &unc_orig,
                        &[full_box],
                        Units::Unit,
                        None,
                        Some(&unc_crop_out),
                        true,
                        &agent_dir,
                        Some(&other_history_dir),
                        key.ticks + 20,
                    )
                    .expect("crop via localhost admin share must return edited flat image");
                    assert!(unc_json.contains("\"edited\":true"));
                    assert!(!has_red_pixel(&fs::read(&unc_crop_out).unwrap()));

                    let unc_pages_dir = out_dir.join("pages-unc-orig");
                    fs::create_dir_all(&unc_pages_dir).unwrap();
                    let unc_pages_json = execute_pages(
                        &unc_orig,
                        32,
                        0,
                        None,
                        Some(&unc_pages_dir),
                        true,
                        &agent_dir,
                        Some(&other_history_dir),
                        key.ticks + 22,
                    )
                    .expect("pages via localhost admin share must return edited flat image");
                    assert!(unc_pages_json.contains("\"edited\":true"));
                    for name in ["page-001.png", "page-002.png"] {
                        assert!(!has_red_pixel(&fs::read(unc_pages_dir.join(name)).unwrap()));
                    }

                    let unc_thumb_out = out_dir.join("crop-unc-thumb.png");
                    let unc_thumb_err = execute_crop(
                        &unc_thumb,
                        &[full_box],
                        Units::Unit,
                        None,
                        Some(&unc_thumb_out),
                        true,
                        &agent_dir,
                        Some(&other_history_dir),
                        key.ticks + 21,
                    )
                    .expect_err("thumb via localhost admin share must be refused");
                    assert!(unc_thumb_err.1.contains("internal Screenz History file"));
                    assert!(!unc_thumb_out.exists());

                    share_subcase_ran = true;
                    println!("localhost_share_subcase: RAN ({unc_orig})");
                }
                Err(e) => {
                    let code = e.raw_os_error().unwrap_or(0);
                    // 5 = ERROR_ACCESS_DENIED, 53 = ERROR_BAD_NETPATH, 67 = ERROR_BAD_NET_NAME, 1203 = ERROR_NO_NET_OR_BAD_PATH
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(code, 5 | 53 | 67 | 1203)
                    {
                        let reason = format!("open failed with os error {code} ({e})");
                        println!("localhost_share_subcase: SKIPPED ({reason})");
                        share_skip_reason = Some(reason);
                    } else {
                        panic!("unexpected error opening localhost share {unc_orig}: {e}");
                    }
                }
            }
        } else {
            let reason = format!("temp path is not a local drive path ({orig_str})");
            println!("localhost_share_subcase: SKIPPED ({reason})");
            share_skip_reason = Some(reason);
        }
        if std::env::var("SCREENZ_REQUIRE_SHARE_TEST").as_deref() == Ok("1") && !share_subcase_ran {
            panic!(
                "SCREENZ_REQUIRE_SHARE_TEST=1 requires localhost share subcase to run, but it was skipped: {}",
                share_skip_reason.as_deref().unwrap_or("unknown reason")
            );
        }

        // 5. Stale flat (marks changed) -> refusal with edits_not_ready and no output written.
        let marks2 = make_blur_marks(key, 30);
        fs::write(&marks_path, &marks2).unwrap();
        for (mode_label, hdir_opt) in [
            ("other-history", Some(other_history_dir.as_path())),
            ("no-history", None),
        ] {
            let stale_crop_out = out_dir.join(format!("crop-{mode_label}-stale.png"));
            let err = execute_crop(
                &orig_path.to_string_lossy(),
                &[full_box],
                Units::Unit,
                None,
                Some(&stale_crop_out),
                true,
                &agent_dir,
                hdir_opt,
                key.ticks + 30,
            )
            .expect_err("stale flat outside history_dir must refuse");
            assert!(
                err.1.contains(EDITS_NOT_READY_CODE),
                "{mode_label}: expected edits_not_ready, got {}",
                err.1
            );
            assert!(!stale_crop_out.exists());

            let stale_pages_dir = out_dir.join(format!("pages-{mode_label}-stale"));
            let perr = execute_pages(
                &orig_path.to_string_lossy(),
                32,
                0,
                None,
                Some(&stale_pages_dir),
                true,
                &agent_dir,
                hdir_opt,
                key.ticks + 31,
            )
            .expect_err("stale flat pages outside history_dir must refuse");
            assert!(
                perr.1.contains(EDITS_NOT_READY_CODE),
                "{mode_label}: expected edits_not_ready, got {}",
                perr.1
            );
            assert!(
                !stale_pages_dir.exists()
                    || fs::read_dir(&stale_pages_dir).unwrap().next().is_none(),
                "refused stale pages must write no output file"
            );
        }
    }

    #[test]
    fn permanent_pending_marker_blocks_cli_by_id_path_and_share_alias_even_without_marks() {
        use screenz_core::history_edits::{
            CaptureKey, EDITS_NOT_READY_CODE, PermanentPendingRecord,
        };

        let root =
            std::env::temp_dir().join(format!("screenz_ops_perm_pending_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let hist_dir = root.join("history");
        let other_hist = root.join("other_history");
        let agent_dir = root.join("agent");
        let out_dir = root.join("out");
        fs::create_dir_all(&hist_dir).unwrap();
        fs::create_dir_all(&other_hist).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let old_key = CaptureKey {
            ticks: 133_900_000_000_099_001,
            width: 40,
            height: 40,
        };
        let new_key = CaptureKey {
            ticks: old_key.ticks,
            width: 24,
            height: 24,
        };
        let make_solid = |w: u32, h: u32, bgra: [u8; 4]| {
            let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
            for px in img.pixels_mut().as_chunks_mut::<4>().0 {
                px.copy_from_slice(&bgra);
            }
            img
        };
        let old_img = make_solid(old_key.width, old_key.height, [20, 20, 200, 255]);
        let new_img = make_solid(new_key.width, new_key.height, [120, 120, 120, 255]);
        let old_png = crate::png::encode_png_straight(&old_img).unwrap();
        let new_png = crate::png::encode_png_straight(&new_img).unwrap();

        let old_path = hist_dir.join(old_key.original_name());
        let new_path = hist_dir.join(new_key.original_name());
        let pending_path = hist_dir.join(old_key.permanent_pending_name());
        fs::write(&old_path, &old_png).unwrap();
        fs::write(&new_path, &new_png).unwrap();
        // Deliberately NO `.marks` file (already deleted mid-cleanup), ONLY `permanent-pending-*.v1`.
        let rec = PermanentPendingRecord {
            old_key,
            new_key,
            part_name: None,
            new_len: 128,
            new_sha256: [0x11; 32],
            needs_thumb: false,
            needs_agent_cleanup: false,
            needs_share_rebind: false,
        };
        fs::write(&pending_path, rec.encode()).unwrap();

        let crop_box = vec![BoxSpec {
            top: 0.0,
            left: 0.0,
            bottom: 10.0,
            right: 10.0,
        }];
        let old_id = old_key
            .original_name()
            .strip_suffix(".png")
            .unwrap()
            .to_owned();
        let new_id = new_key
            .original_name()
            .strip_suffix(".png")
            .unwrap()
            .to_owned();

        // 1. By ID (old and new) -> refused with edits_not_ready.
        for id in [&old_id, &new_id] {
            let out = out_dir.join(format!("by-id-{id}.png"));
            let err = execute_crop(
                id,
                &crop_box,
                Units::Px,
                None,
                Some(&out),
                true,
                &agent_dir,
                Some(&hist_dir),
                old_key.ticks + 10,
            )
            .expect_err("pending permanent edit must refuse by ID");
            assert!(err.1.contains(EDITS_NOT_READY_CODE), "got {}", err.1);
            assert!(!out.exists());
        }

        // 2. By local path AND by share/alias path (history_dir = None or other_hist) -> refused with edits_not_ready.
        for (label, hdir_opt) in [
            ("known_hist", Some(hist_dir.as_path())),
            ("other_hist", Some(other_hist.as_path())),
            ("none_hist", None),
        ] {
            for target in [&old_path, &new_path] {
                let out = out_dir.join(format!("crop-{label}.png"));
                let err = execute_crop(
                    &target.to_string_lossy(),
                    &crop_box,
                    Units::Px,
                    None,
                    Some(&out),
                    true,
                    &agent_dir,
                    hdir_opt,
                    old_key.ticks + 20,
                )
                .expect_err("pending permanent edit must refuse by path");
                assert!(
                    err.1.contains(EDITS_NOT_READY_CODE),
                    "{label}: got {}",
                    err.1
                );
                assert!(!out.exists());

                let pdir = out_dir.join(format!("pages-{label}"));
                let perr = execute_pages(
                    &target.to_string_lossy(),
                    16,
                    0,
                    None,
                    Some(&pdir),
                    true,
                    &agent_dir,
                    hdir_opt,
                    old_key.ticks + 21,
                )
                .expect_err("pending permanent edit must refuse pages");
                assert!(
                    perr.1.contains(EDITS_NOT_READY_CODE),
                    "{label}: got {}",
                    perr.1
                );
            }
        }

        // 3. Passing the pending file itself as input is refused as an internal file.
        let pending_err = execute_crop(
            &pending_path.to_string_lossy(),
            &crop_box,
            Units::Px,
            None,
            Some(&out_dir.join("pending-raw.png")),
            true,
            &agent_dir,
            None,
            old_key.ticks + 25,
        )
        .expect_err("pending file itself must be refused");
        assert!(
            pending_err.1.contains("internal Screenz History file"),
            "got {}",
            pending_err.1
        );

        // 4. Once cleanup finishes (old_path + pending_path removed), new_key serves as an UNEDITED capture.
        fs::remove_file(&old_path).unwrap();
        fs::remove_file(&pending_path).unwrap();
        let done_out = out_dir.join("done.png");
        let ok = execute_crop(
            &new_id,
            &crop_box,
            Units::Px,
            None,
            Some(&done_out),
            true,
            &agent_dir,
            Some(&hist_dir),
            old_key.ticks + 30,
        )
        .expect("completed permanent edit must succeed as unedited capture");
        assert!(done_out.is_file());
        assert!(
            !ok.contains("\"edited\":true"),
            "permanent edit must be served as unedited capture: {ok}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn t_g_cli_alias_handle_opened_before_permanent_job_is_refused_after_completion() {
        use screenz_core::history_edits::{CAPTURE_UNREADABLE_CODE, CaptureKey};
        use std::sync::atomic::{AtomicU64, Ordering};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "screenz_cli_tg_alias_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let hist_dir = root.join("history");
        let agent_dir = root.join("agent");
        let out_dir = root.join("out");
        fs::create_dir_all(&hist_dir).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();

        let make_solid_png = |r: u8, g: u8, b: u8, w: u32, h: u32| -> Vec<u8> {
            let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
            for px in img.pixels_mut().as_chunks_mut::<4>().0 {
                *px = [b, g, r, 255];
            }
            png::encode_png(&img, false).unwrap()
        };

        let crop_box = vec![BoxSpec {
            top: 0.0,
            left: 0.0,
            bottom: 10.0,
            right: 10.0,
        }];

        // Case 1 (new-key crop): handle opened via alias path BEFORE permanent job deletes old_key
        // and removes marks + pending marker -> post-read handle identity check MUST refuse!
        let old_key = CaptureKey {
            ticks: 133_900_000_000_077_001,
            width: 32,
            height: 32,
        };
        let old_path = hist_dir.join(old_key.original_name());
        fs::write(&old_path, make_solid_png(220, 20, 20, 32, 32)).unwrap();
        let old_path_for_hook = old_path.clone();
        set_after_open_alias_hook(Some(Box::new(move |_final_path| {
            fs::remove_file(&old_path_for_hook).unwrap();
        })));
        let out1 = out_dir.join("alias-deleted.png");
        let err1 = execute_crop(
            &old_path.to_string_lossy(),
            &crop_box,
            Units::Px,
            None,
            Some(&out1),
            true,
            &agent_dir,
            None,
            old_key.ticks + 10,
        )
        .expect_err("pre-opened handle to deleted old original must be refused");
        set_after_open_alias_hook(None);
        assert!(err1.1.contains(CAPTURE_UNREADABLE_CODE), "got {}", err1.1);
        assert!(!out1.exists());

        // Case 2 (same-key replace): handle opened BEFORE permanent job replaces K.png with a new
        // file (new NTFS file index) -> post-read handle identity mismatch MUST refuse!
        let same_key = CaptureKey {
            ticks: 133_900_000_000_077_002,
            width: 32,
            height: 32,
        };
        let same_path = hist_dir.join(same_key.original_name());
        fs::write(&same_path, make_solid_png(220, 20, 20, 32, 32)).unwrap();
        let replacement_png = make_solid_png(80, 80, 80, 32, 32);
        let same_path_for_hook = same_path.clone();
        let tmp_repl = hist_dir.join("replacement.tmp");
        set_after_open_alias_hook(Some(Box::new(move |_final_path| {
            // Unlink the old file (succeeds via FILE_SHARE_DELETE) and place a new file with a
            // different NTFS file index at the exact same path, simulating a replacement while
            // the alias reader holds the old handle.
            fs::write(&tmp_repl, &replacement_png).unwrap();
            fs::remove_file(&same_path_for_hook).unwrap();
            fs::rename(&tmp_repl, &same_path_for_hook).unwrap();
        })));
        let out2 = out_dir.join("alias-replaced.png");
        let err2 = execute_crop(
            &same_path.to_string_lossy(),
            &crop_box,
            Units::Px,
            None,
            Some(&out2),
            true,
            &agent_dir,
            None,
            same_key.ticks + 10,
        )
        .expect_err("pre-opened handle to replaced same-key original must be refused");
        set_after_open_alias_hook(None);
        assert!(err2.1.contains(CAPTURE_UNREADABLE_CODE), "got {}", err2.1);
        assert!(!out2.exists());

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
type AliasHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    static AFTER_OPEN_ALIAS_HOOK: std::cell::RefCell<Option<AliasHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_after_open_alias_hook(hook: Option<AliasHook>) {
    AFTER_OPEN_ALIAS_HOOK.with(|h| *h.borrow_mut() = hook);
}

#[cfg(test)]
fn run_after_open_alias_hook(final_path: &Path) {
    AFTER_OPEN_ALIAS_HOOK.with(|h| {
        if let Some(cb) = h.borrow_mut().as_mut() {
            cb(final_path);
        }
    });
}
