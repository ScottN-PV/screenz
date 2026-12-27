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
    })
}

fn is_direct_child_of_canonical_dir(file_path: &Path, dir: &Path) -> bool {
    let Some(parent) = file_path.parent() else {
        return false;
    };
    let (Ok(canon_parent), Ok(canon_dir)) = (fs::canonicalize(parent), fs::canonicalize(dir))
    else {
        return false;
    };
    canon_parent == canon_dir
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
    if !looks_like_file_path(raw) && !Path::new(raw).is_file() {
        match resolve_agent_full_res(agent_dir, raw, now_ticks, 0) {
            Ok(resolved) => return Ok(resolved),
            Err((3, msg)) => {
                if raw.starts_with("screenz-")
                    && let Some(hdir) = history_dir
                {
                    let candidate = hdir.join(format!("{raw}.png"));
                    if let Ok(meta) = fs::symlink_metadata(&candidate)
                        && history::is_regular(&meta)
                    {
                        return Ok(ResolvedInput {
                            label: candidate.to_string_lossy().into_owned(),
                            path: candidate,
                            source_id: None,
                            scale: None,
                            origin: None,
                            strict: true,
                        });
                    }
                }
                return Err((3, msg));
            }
            Err(other) => return Err(other),
        }
    }

    let abs = history::resolve_full_path(Path::new(raw)).map_err(|e| (1, e))?;
    let meta = fs::metadata(&abs).map_err(|e| {
        (
            1,
            format!("Cannot open input image '{}': {e}", abs.display()),
        )
    })?;
    if !meta.is_file() {
        return Err((1, format!("Input path '{}' is not a file.", abs.display())));
    }

    // Only inspect a sibling sidecar if `abs` is directly inside the real canonical `agent_dir`.
    if let Some(sidecar) = agent::read_agent_sidecar_if_in_store(&abs, agent_dir) {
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
        });
    }

    let strict = history_dir.is_some_and(|hdir| is_direct_child_of_canonical_dir(&abs, hdir));

    Ok(ResolvedInput {
        label: abs.to_string_lossy().into_owned(),
        path: abs,
        source_id: None,
        scale: None,
        origin: None,
        strict,
    })
}

const MAX_PNG_FILE_BYTES: u64 = 400 << 20;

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
        let mut s = format!(
            "{{\"id\":{},\"path\":{},\"width\":{},\"height\":{},\"scale\":{},\"origin\":{},\"source\":{},\"time\":{},\"expires\":{}",
            json::format_opt_str(self.id.as_deref()),
            json::escape(&self.path.to_string_lossy()),
            self.width,
            self.height,
            json::format_scale(Some(self.scale)),
            json::format_origin(self.origin),
            json::escape(&self.source),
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

    let full = if is_mcp || resolved.strict {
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
            let mut item = format!(
                "{{\"id\":{},\"path\":{},\"width\":{},\"height\":{},\"x\":{},\"y\":{},\"origin\":{},\"source\":{},\"source_width\":{},\"source_height\":{},\"time\":{},\"expires\":{}",
                json::format_opt_str(id.as_deref()),
                json::escape(&path.to_string_lossy()),
                rect.width,
                rect.height,
                rect.x,
                rect.y,
                json::format_origin(crop_origin),
                json::escape(&resolved.label),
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
        format!(
            "{{\"source\":{},\"width\":{},\"height\":{},\"items\":[{}]}}",
            json::escape(&resolved.label),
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
    let full = if is_mcp || resolved.strict {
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
    Ok((
        format!(
            "{{\"source\":{},\"width\":{src_w},\"height\":{src_h},\"pages\":[{}]}}",
            json::escape(&resolved.label),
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
}
