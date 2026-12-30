//! Shared pure-Rust validation and binding logic for edited History captures.
//!
//! Edited captures keep their original PNG intact and store non-destructive marks in
//! `<name>.png.marks` (`SZM\x01`) plus a full-size rendered PNG in `<name>.flat.png`.
//! The flat PNG carries a private ancillary chunk (`szMk`) before `IDAT` containing the
//! SHA-256 digest of the exact marks bytes it was rendered from.
//!
//! Readers decide between [`CaptureDecision::Original`], [`CaptureDecision::Flat`], and
//! [`CaptureDecision::Refuse`] by reading in the strict order: marks, flat, marks again
//! (equal both times), and never fall back to the original when marks exist and are non-empty.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

/// Current marks sidecar magic header (`SZM` + version `1`).
pub const MARKS_MAGIC: &[u8; 4] = b"SZM\x01";
/// Maximum accepted `.marks` sidecar size in bytes (1 MiB).
pub const MAX_MARKS_BYTES: u64 = 1 << 20;
/// Maximum accepted `.flat.png` file size in bytes (400 MiB).
pub const MAX_FLAT_PNG_BYTES: u64 = 400 << 20;
/// Maximum plausible rendered width in pixels.
pub const MAX_FLAT_WIDTH: u32 = 16_384;
/// Maximum plausible rendered height in pixels (matches scrolling capture limit).
pub const MAX_FLAT_HEIGHT: u32 = 60_000;
/// Maximum plausible uncompressed BGRA pixel bytes for tall scrolling captures (256 MiB).
pub const MAX_FLAT_PIXEL_BYTES: u64 = 256 << 20;
/// Maximum bytes scanned before `IDAT` when inspecting PNG headers.
const MAX_PRE_IDAT_SCAN_BYTES: u64 = 1 << 20;
/// Standard 8-byte PNG file signature.
pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
/// Standard 12-byte PNG `IEND` chunk.
const PNG_IEND_CHUNK: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
/// Private PNG ancillary chunk type holding the 32-byte SHA-256 of the `.marks` bytes.
/// Lowercase `'s'` = ancillary, lowercase `'z'` = private, uppercase `'M'` = reserved,
/// lowercase `'k'` = unsafe to copy across edits.
pub const FLAT_CHUNK_TYPE: [u8; 4] = *b"szMk";
/// Filename prefix for a pending permanent-edit cleanup marker (`permanent-pending-<18-digits>.v1`).
pub const PERMANENT_PENDING_PREFIX: &str = "permanent-pending-";
/// Filename suffix for a pending permanent-edit cleanup marker.
pub const PERMANENT_PENDING_SUFFIX: &str = ".v1";
/// Header magic line inside a pending permanent-edit cleanup marker file.
pub const PERMANENT_PENDING_MAGIC: &str = "SZP1";
/// Maximum size in bytes accepted for a pending permanent-edit cleanup marker file.
pub const MAX_PERMANENT_PENDING_BYTES: u64 = 4096;
/// Stable machine error code returned when an edited capture has no valid flat file.
pub const EDITS_NOT_READY_CODE: &str = "edits_not_ready";
/// Stable machine error code returned when an unedited capture file cannot be read.
pub const CAPTURE_UNREADABLE_CODE: &str = "capture_unreadable";
/// User-facing refusal sentence returned when an edited capture is mid-save or stale.
pub const EDITS_NOT_READY_MESSAGE: &str =
    "This edited capture is not ready yet. Ask the user to open Screenz History and try again.";
/// User-facing refusal sentence returned when `.marks` is damaged, unreadable, or of an unknown version.
pub const EDITS_UNREADABLE_MESSAGE: &str =
    "The edits of this capture cannot be read; ask the user.";
/// User-facing refusal sentence returned when an edited capture has no rendered flat file yet
/// (for example older captures or items skipped by size-bounded backfill).
pub const EDITS_NOT_PREPARED_MESSAGE: &str =
    "The edited picture is not prepared; ask the user to open this capture in Screenz History.";
/// User-facing refusal sentence returned when an unedited capture file is missing, locked, or too large.
pub const CAPTURE_UNREADABLE_MESSAGE: &str = "The capture file cannot be read.";

/// Key identifying a History capture by its UTC FILETIME ticks and original dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct CaptureKey {
    pub ticks: u64,
    pub width: u32,
    pub height: u32,
}

impl CaptureKey {
    /// Original capture PNG filename (`screenz-<18-digit-ticks>-<w>x<h>.png`).
    pub fn original_name(self) -> String {
        format!(
            "screenz-{:018}-{}x{}.png",
            self.ticks, self.width, self.height
        )
    }

    /// Marks sidecar filename (`screenz-<18-digit-ticks>-<w>x<h>.png.marks`).
    pub fn marks_name(self) -> String {
        format!("{}.marks", self.original_name())
    }

    /// Rendered flat PNG filename (`screenz-<18-digit-ticks>-<w>x<h>.flat.png`).
    pub fn flat_name(self) -> String {
        format!(
            "screenz-{:018}-{}x{}.flat.png",
            self.ticks, self.width, self.height
        )
    }

    /// Thumbnail PNG filename (`screenz-<18-digit-ticks>-<w>x<h>.thumb.png`).
    pub fn thumb_name(self) -> String {
        format!(
            "screenz-{:018}-{}x{}.thumb.png",
            self.ticks, self.width, self.height
        )
    }

    /// OCR text sidecar filename (`screenz-<18-digit-ticks>-<w>x<h>.png.ocr`).
    pub fn ocr_name(self) -> String {
        format!("{}.ocr", self.original_name())
    }

    /// OCR busy marker filename (`screenz-<18-digit-ticks>-<w>x<h>.png.ocr.busy`).
    pub fn ocr_busy_name(self) -> String {
        format!("{}.ocr.busy", self.original_name())
    }

    /// Share metadata sidecar filename (`screenz-<18-digit-ticks>-<w>x<h>.png.share`).
    pub fn share_name(self) -> String {
        format!("{}.share", self.original_name())
    }

    /// Per-capture pending permanent-edit marker filename (`permanent-pending-<18-digit-ticks>.v1`).
    /// Keyed by `ticks` so both the old key and a cropped new key map to the same marker.
    pub fn permanent_pending_name(self) -> String {
        permanent_pending_file_name(self.ticks)
    }

    /// Parses a History capture filename (`original` or `.flat.png`) into `(key, is_flat)`.
    pub fn parse_png_name(name: &str) -> Option<(Self, bool)> {
        let raw = name.strip_prefix("screenz-")?.strip_suffix(".png")?;
        if raw.ends_with(".thumb") {
            return None;
        }
        let (core, is_flat) = match raw.strip_suffix(".flat") {
            Some(stripped) => (stripped, true),
            None => (raw, false),
        };
        let (stamp, size) = core.split_once('-')?;
        let (w, h) = size.split_once('x')?;
        let key = Self {
            ticks: stamp.parse().ok()?,
            width: w.parse().ok()?,
            height: h.parse().ok()?,
        };
        let expected = if is_flat {
            key.flat_name()
        } else {
            key.original_name()
        };
        (stamp.len() == 18 && is_plausible_dimensions(key.width, key.height) && name == expected)
            .then_some((key, is_flat))
    }
}

/// Formats the canonical pending permanent-edit filename for `ticks`.
pub fn permanent_pending_file_name(ticks: u64) -> String {
    format!("{PERMANENT_PENDING_PREFIX}{ticks:018}{PERMANENT_PENDING_SUFFIX}")
}

/// Parses a canonical `permanent-pending-<18-digits>.v1` filename into its `ticks`.
pub fn parse_permanent_pending_name(name: &str) -> Option<u64> {
    let raw = name
        .strip_prefix(PERMANENT_PENDING_PREFIX)?
        .strip_suffix(PERMANENT_PENDING_SUFFIX)?;
    if raw.len() != 18 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ticks: u64 = raw.parse().ok()?;
    (name == permanent_pending_file_name(ticks)).then_some(ticks)
}

fn is_canonical_part_for_base(name: &str, allowed_base: &str) -> bool {
    let Some(without_part) = name.strip_suffix(".part") else {
        return false;
    };
    let Some((prefix, seq)) = without_part.rsplit_once('.') else {
        return false;
    };
    let Some((base, pid)) = prefix.rsplit_once('.') else {
        return false;
    };
    base == allowed_base
        && pid
            .parse::<u32>()
            .is_ok_and(|n| n != 0 && n.to_string() == pid)
        && seq.parse::<u64>().is_ok_and(|n| n.to_string() == seq)
}

fn encode_hex_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = nibble(bytes[i * 2])?;
        let lo = nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// Probe result for a single auxiliary path during permanent-edit crash recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeState {
    Present,
    NotFound,
    Error,
}

/// Verification result for the committed destination file (`new_key`) during recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewFileState {
    MatchesHash,
    DiffersHash,
    NotFound,
    Error,
}

/// Pure recovery decision for a `permanent-pending-<ticks>.v1` marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryDecision {
    Committed,
    NotCommittedRollback,
    UnknownKeepMarker,
}

/// Pure decision table for permanent-edit crash recovery:
/// - `part_name = None` (written only after commit) -> `Committed`, always.
/// - `new_file == MatchesHash` -> `Committed`.
/// - `new_file == Error` (cannot be read/hashed, any error except positive `NotFound`) -> `UnknownKeepMarker`.
/// - `new_file == NotFound` AND `part_file == NotFound` AND `old_original == NotFound` -> `Committed`
///   (new capture was removed externally after commit + old original delete; clean up leftover companions).
/// - `new_file` is `NotFound` or `DiffersHash`, AND (`part_file == Present` OR `old_original == Present`) -> `NotCommittedRollback`.
/// - Anything else (including any `Error` probe) -> `UnknownKeepMarker`.
pub fn decide_permanent_recovery(
    has_part_name: bool,
    new_file: NewFileState,
    part_file: ProbeState,
    old_original: ProbeState,
) -> RecoveryDecision {
    if !has_part_name {
        return RecoveryDecision::Committed;
    }
    match new_file {
        NewFileState::MatchesHash => RecoveryDecision::Committed,
        NewFileState::Error => RecoveryDecision::UnknownKeepMarker,
        NewFileState::NotFound
            if part_file == ProbeState::NotFound && old_original == ProbeState::NotFound =>
        {
            RecoveryDecision::Committed
        }
        NewFileState::NotFound | NewFileState::DiffersHash => {
            if part_file == ProbeState::Present || old_original == ProbeState::Present {
                RecoveryDecision::NotCommittedRollback
            } else {
                RecoveryDecision::UnknownKeepMarker
            }
        }
    }
}

/// Durable pending-cleanup record written and flushed BEFORE committing a permanent-edit
/// replacement. Recovery derives all fixed capture filenames from `old_key`/`new_key` and
/// discovers extra `.part` files at recovery time; the record stores no free list of names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermanentPendingRecord {
    pub old_key: CaptureKey,
    pub new_key: CaptureKey,
    pub part_name: Option<String>,
    pub new_len: u64,
    pub new_sha256: [u8; 32],
    pub needs_thumb: bool,
    pub needs_agent_cleanup: bool,
    pub needs_share_rebind: bool,
}

impl PermanentPendingRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(PERMANENT_PENDING_MAGIC);
        out.push('\n');
        out.push_str("old=");
        out.push_str(&self.old_key.original_name());
        out.push('\n');
        out.push_str("new=");
        out.push_str(&self.new_key.original_name());
        out.push('\n');
        if let Some(ref part) = self.part_name {
            out.push_str("part=");
            out.push_str(part);
            out.push('\n');
        }
        out.push_str(&format!("new_len={}\n", self.new_len));
        out.push_str("new_sha256=");
        out.push_str(&encode_hex_32(&self.new_sha256));
        out.push('\n');
        out.push_str(if self.needs_thumb {
            "needs_thumb=1\n"
        } else {
            "needs_thumb=0\n"
        });
        out.push_str(if self.needs_agent_cleanup {
            "needs_agent_cleanup=1\n"
        } else {
            "needs_agent_cleanup=0\n"
        });
        out.push_str(if self.needs_share_rebind {
            "needs_share_rebind=1\n"
        } else {
            "needs_share_rebind=0\n"
        });
        out.push_str("end\n");
        out.into_bytes()
    }

    pub fn decode(expected_ticks: u64, bytes: &[u8]) -> Option<Self> {
        if (bytes.len() as u64) > MAX_PERMANENT_PENDING_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != PERMANENT_PENDING_MAGIC {
            return None;
        }
        let mut old_key: Option<CaptureKey> = None;
        let mut new_key: Option<CaptureKey> = None;
        let mut part_name: Option<String> = None;
        let mut new_len: Option<u64> = None;
        let mut new_sha256: Option<[u8; 32]> = None;
        let mut needs_thumb: Option<bool> = None;
        let mut needs_agent_cleanup: Option<bool> = None;
        let mut needs_share_rebind: Option<bool> = None;
        let mut saw_end = false;

        for line in lines {
            if saw_end {
                if line.is_empty() {
                    continue;
                }
                return None;
            }
            if line == "end" {
                saw_end = true;
                continue;
            }
            if line.is_empty() {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            match k {
                "old" => {
                    let (key, is_flat) = CaptureKey::parse_png_name(v)?;
                    if is_flat || key.ticks != expected_ticks || old_key.is_some() {
                        return None;
                    }
                    old_key = Some(key);
                }
                "new" => {
                    let (key, is_flat) = CaptureKey::parse_png_name(v)?;
                    if is_flat || key.ticks != expected_ticks || new_key.is_some() {
                        return None;
                    }
                    new_key = Some(key);
                }
                "part" => {
                    if part_name.is_some() {
                        return None;
                    }
                    part_name = Some(v.to_owned());
                }
                "new_len" => {
                    if new_len.is_some() {
                        return None;
                    }
                    let len: u64 = v.parse().ok()?;
                    if len == 0 || len > MAX_FLAT_PNG_BYTES || len.to_string() != v {
                        return None;
                    }
                    new_len = Some(len);
                }
                "new_sha256" => {
                    if new_sha256.is_some() {
                        return None;
                    }
                    new_sha256 = Some(decode_hex_32(v)?);
                }
                "needs_thumb" => {
                    if needs_thumb.is_some() {
                        return None;
                    }
                    needs_thumb = Some(match v {
                        "1" => true,
                        "0" => false,
                        _ => return None,
                    });
                }
                "needs_agent_cleanup" => {
                    if needs_agent_cleanup.is_some() {
                        return None;
                    }
                    needs_agent_cleanup = Some(match v {
                        "1" => true,
                        "0" => false,
                        _ => return None,
                    });
                }
                "needs_share_rebind" => {
                    if needs_share_rebind.is_some() {
                        return None;
                    }
                    needs_share_rebind = Some(match v {
                        "1" => true,
                        "0" => false,
                        _ => return None,
                    });
                }
                _ => return None,
            }
        }

        if !saw_end {
            return None;
        }
        let old_key = old_key?;
        let new_key = new_key?;
        let new_len = new_len?;
        let new_sha256 = new_sha256?;
        let needs_thumb = needs_thumb?;
        let needs_agent_cleanup = needs_agent_cleanup?;
        let needs_share_rebind = needs_share_rebind?;
        if let Some(ref p) = part_name
            && !is_canonical_part_for_base(p, &new_key.original_name())
        {
            return None;
        }

        Some(Self {
            old_key,
            new_key,
            part_name,
            new_len,
            new_sha256,
            needs_thumb,
            needs_agent_cleanup,
            needs_share_rebind,
        })
    }
}

/// Returns `true` if `(width, height)` is within Screenz's capture size bounds.
pub fn is_plausible_dimensions(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_FLAT_WIDTH
        && height <= MAX_FLAT_HEIGHT
        && (height <= 16_384
            || u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(4)
                <= MAX_FLAT_PIXEL_BYTES)
}

/// Summary parsed from a validated `SZM\x01` marks sidecar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarksSummary {
    pub is_empty: bool,
    pub mark_count: u32,
    pub rendered_width: u32,
    pub rendered_height: u32,
}

/// Validation failures when decoding a marks sidecar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarksError {
    UnknownVersion,
    KeyMismatch,
    Damaged,
}

/// Reason a capture read was refused rather than serving the original or a stale flat file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefuseReason {
    MarksUnreadable,
    MarksUnknownVersion,
    MarksDamaged,
    FlatMissing,
    FlatNotRegular,
    FlatTooLarge,
    FlatUnreadable,
    FlatNotPng,
    FlatImplausibleSize,
    FlatMissingBinding,
    FlatHashMismatch,
    MarksChanged,
    PermanentPending,
    OriginalMissing,
    OriginalNotRegular,
    OriginalTooLarge,
    OriginalUnreadable,
}

impl RefuseReason {
    /// Returns `true` when this refusal relates to edits rather than reading an unedited original.
    pub const fn is_edit_related(self) -> bool {
        !matches!(
            self,
            Self::OriginalMissing
                | Self::OriginalNotRegular
                | Self::OriginalTooLarge
                | Self::OriginalUnreadable
        )
    }

    /// Stable machine code for CLI/MCP error responses.
    pub const fn code(self) -> &'static str {
        if self.is_edit_related() {
            EDITS_NOT_READY_CODE
        } else {
            CAPTURE_UNREADABLE_CODE
        }
    }

    /// User-facing refusal message for CLI/MCP error responses.
    pub const fn message(self) -> &'static str {
        match self {
            Self::MarksDamaged | Self::MarksUnknownVersion | Self::MarksUnreadable => {
                EDITS_UNREADABLE_MESSAGE
            }
            Self::FlatMissing => EDITS_NOT_PREPARED_MESSAGE,
            Self::OriginalMissing
            | Self::OriginalNotRegular
            | Self::OriginalTooLarge
            | Self::OriginalUnreadable => CAPTURE_UNREADABLE_MESSAGE,
            Self::FlatNotRegular
            | Self::FlatTooLarge
            | Self::FlatUnreadable
            | Self::FlatNotPng
            | Self::FlatImplausibleSize
            | Self::FlatMissingBinding
            | Self::FlatHashMismatch
            | Self::MarksChanged
            | Self::PermanentPending => EDITS_NOT_READY_MESSAGE,
        }
    }

    /// Short internal label for diagnostics and logs.
    pub const fn diagnostic(self) -> &'static str {
        match self {
            Self::MarksUnreadable => "marks file unreadable",
            Self::MarksUnknownVersion => "marks file has an unsupported version",
            Self::MarksDamaged => "marks file is damaged or does not match capture key",
            Self::FlatMissing => "rendered edited image is missing",
            Self::FlatNotRegular => "rendered edited image is not a regular file",
            Self::FlatTooLarge => "rendered edited image exceeds size limit",
            Self::FlatUnreadable => "rendered edited image could not be read",
            Self::FlatNotPng => "rendered edited image is not a valid PNG",
            Self::FlatImplausibleSize => "rendered edited image dimensions are not plausible",
            Self::FlatMissingBinding => "rendered edited image is missing its marks binding",
            Self::FlatHashMismatch => "rendered edited image does not match current marks",
            Self::MarksChanged => "marks changed while verifying edited image",
            Self::PermanentPending => "permanent edit cleanup is pending",
            Self::OriginalMissing => "original capture image is missing",
            Self::OriginalNotRegular => "original capture image is not a regular file",
            Self::OriginalTooLarge => "original capture image exceeds size limit",
            Self::OriginalUnreadable => "original capture image could not be read",
        }
    }
}

/// Result of reading a bounded regular file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    NotFound,
    NotRegular,
    TooLarge,
    IoError,
    Bytes(Vec<u8>),
}

/// Verified header information extracted from a `.flat.png` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlatPngInfo {
    pub width: u32,
    pub height: u32,
    pub marks_sha256: [u8; 32],
}

/// Result of inspecting a `.flat.png` header without loading all `IDAT` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlatHeaderOutcome {
    NotFound,
    NotRegular,
    TooLarge,
    IoError,
    Valid(FlatPngInfo),
    Invalid(RefuseReason),
}

/// Decision for which image source a History reader may serve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureDecision {
    Original,
    Flat {
        path: PathBuf,
        width: u32,
        height: u32,
        marks_sha256: [u8; 32],
    },
    Refuse(RefuseReason),
}

/// Decision plus already-read validated PNG bytes (eliminates TOCTOU between verify and decode
/// for both original and edited captures).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureBytesDecision {
    Original {
        path: PathBuf,
        png_bytes: Vec<u8>,
    },
    Flat {
        path: PathBuf,
        width: u32,
        height: u32,
        marks_sha256: [u8; 32],
        png_bytes: Vec<u8>,
    },
    Refuse(RefuseReason),
}

/// File I/O abstraction used by [`decide_capture`] and [`decide_capture_with_bytes`] so both
/// real filesystem readers and deterministic unit tests share the exact decision state machine.
pub trait HistoryFileReader {
    /// Reads the `.marks` sidecar (regular file, bounded to [`MAX_MARKS_BYTES`]).
    fn read_marks(&mut self, path: &Path) -> ReadOutcome;

    /// Inspects the `.flat.png` header and `szMk` chunk without requiring full-file buffering.
    fn inspect_flat(
        &mut self,
        path: &Path,
        expected_dims: (u32, u32),
        max_bytes: u64,
    ) -> FlatHeaderOutcome;

    /// Reads the full `.flat.png` bytes (regular file, bounded to `max_bytes`).
    fn read_flat_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome;

    /// Reads the full original capture `.png` bytes (regular file, bounded to `max_bytes`).
    fn read_original_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome;

    /// Returns `true` if a pending permanent-edit marker file exists for this capture's ticks
    /// (or if probing the marker fails with any error other than `NotFound`, failing closed).
    fn permanent_pending_exists(&mut self, _path: &Path) -> bool {
        false
    }

    /// Confirms that the original capture file still exists as a regular file at `path`.
    /// Checked AFTER the final `permanent_pending_exists` probe so an overlapping permanent-edit
    /// job (which deletes the old original before removing the pending marker) can never slip past.
    fn original_exists(&mut self, _path: &Path) -> bool {
        true
    }
}

/// FNV-1a 64-bit hash matching the trailing checksum in `SZM\x01` marks sidecars.
pub fn fnv1a_64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

/// Standard FIPS 180-4 SHA-256 digest (pure Rust, zero dependencies).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let compress = |h: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };

    let (chunks, rem) = data.as_chunks::<64>();
    for block in chunks {
        compress(&mut h, block);
    }
    let mut pad = [0u8; 128];
    pad[..rem.len()].copy_from_slice(rem);
    pad[rem.len()] = 0x80;
    let total_len = if rem.len() < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    pad[total_len - 8..total_len].copy_from_slice(&bit_len.to_be_bytes());

    let b0: &[u8; 64] = pad[0..64].try_into().unwrap();
    compress(&mut h, b0);
    if total_len == 128 {
        let b1: &[u8; 64] = pad[64..128].try_into().unwrap();
        compress(&mut h, b1);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Standard PNG IEEE 802.3 CRC-32.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Validates a `.marks` sidecar against `key` (magic, version, key, trailing FNV-1a checksum,
/// mark count, mark bounds, and text constraints) and returns its [`MarksSummary`].
pub fn parse_marks_header(key: CaptureKey, bytes: &[u8]) -> Result<MarksSummary, MarksError> {
    if bytes.len() < 4 {
        return Err(MarksError::Damaged);
    }
    if &bytes[..3] == b"SZM" && bytes[3] != MARKS_MAGIC[3] {
        return Err(MarksError::UnknownVersion);
    }
    if !bytes.starts_with(MARKS_MAGIC) {
        return Err(MarksError::Damaged);
    }
    let Some((data, sum)) = bytes
        .len()
        .checked_sub(8)
        .and_then(|n| bytes.split_at_checked(n))
    else {
        return Err(MarksError::Damaged);
    };
    if fnv1a_64(data).to_le_bytes() != sum {
        return Err(MarksError::Damaged);
    }

    fn get<const N: usize>(b: &mut &[u8]) -> Result<[u8; N], MarksError> {
        let head = b.split_off(..N).ok_or(MarksError::Damaged)?;
        head.try_into().map_err(|_| MarksError::Damaged)
    }

    let mut b = data.strip_prefix(MARKS_MAGIC).ok_or(MarksError::Damaged)?;
    let ticks = u64::from_le_bytes(get(&mut b)?);
    let _thumb_hash = u64::from_le_bytes(get(&mut b)?);
    let width = u32::from_le_bytes(get(&mut b)?);
    let height = u32::from_le_bytes(get(&mut b)?);
    if ticks != key.ticks || width != key.width || height != key.height {
        return Err(MarksError::KeyMismatch);
    }
    if !is_plausible_dimensions(width, height) {
        return Err(MarksError::Damaged);
    }
    let count = u32::from_le_bytes(get(&mut b)?);
    if count > 256 {
        return Err(MarksError::Damaged);
    }

    let max_x = i32::try_from(width).map_err(|_| MarksError::Damaged)?;
    let max_y = i32::try_from(height).map_err(|_| MarksError::Damaged)?;
    let in_bounds = |x: i32, y: i32| x >= 0 && y >= 0 && x < max_x && y < max_y;

    let mut crops = 0usize;
    let mut rendered_width = width;
    let mut rendered_height = height;
    let mut total_text_bytes = 0usize;

    for _ in 0..count {
        let [kind, color, stroke_width] = get(&mut b)?;
        let ax = i32::from_le_bytes(get(&mut b)?);
        let ay = i32::from_le_bytes(get(&mut b)?);
        let bx = i32::from_le_bytes(get(&mut b)?);
        let by = i32::from_le_bytes(get(&mut b)?);
        let raw_len = i32::from_le_bytes(get(&mut b)?);
        let len = usize::try_from(raw_len).map_err(|_| MarksError::Damaged)?;
        let text_bytes = b.split_off(..len).ok_or(MarksError::Damaged)?;
        let text = std::str::from_utf8(text_bytes).map_err(|_| MarksError::Damaged)?;

        // Valid stored kinds match editor::Tool: 1=Crop, 2=Arrow, 3=Box, 4=Text, 5=Blur (0=Select invalid).
        if !(1..=5).contains(&kind) || color >= 5 || stroke_width >= 3 {
            return Err(MarksError::Damaged);
        }
        if !in_bounds(ax, ay) || !in_bounds(bx, by) {
            return Err(MarksError::Damaged);
        }
        if (kind == 4) != !text.is_empty() || text.contains('\0') {
            return Err(MarksError::Damaged);
        }
        total_text_bytes = total_text_bytes.saturating_add(text.len());
        if total_text_bytes > 65_536 {
            return Err(MarksError::Damaged);
        }
        let utf16_units =
            text.encode_utf16().count() + text.bytes().filter(|&c| c == b'\n').count();
        if utf16_units > 4096 {
            return Err(MarksError::Damaged);
        }
        if kind == 1 {
            crops += 1;
            if crops > 1 {
                return Err(MarksError::Damaged);
            }
            rendered_width = ax.abs_diff(bx).saturating_add(1);
            rendered_height = ay.abs_diff(by).saturating_add(1);
        }
    }

    if !b.is_empty() {
        return Err(MarksError::Damaged);
    }

    Ok(MarksSummary {
        is_empty: count == 0,
        mark_count: count,
        rendered_width,
        rendered_height,
    })
}

/// Encodes the 44-byte `szMk` PNG ancillary chunk carrying `marks_sha256`.
pub fn encode_marks_chunk(marks_sha256: &[u8; 32]) -> [u8; 44] {
    let mut chunk = [0u8; 44];
    chunk[0..4].copy_from_slice(&32u32.to_be_bytes());
    chunk[4..8].copy_from_slice(&FLAT_CHUNK_TYPE);
    chunk[8..40].copy_from_slice(marks_sha256);
    let crc = crc32_ieee(&chunk[4..40]);
    chunk[40..44].copy_from_slice(&crc.to_be_bytes());
    chunk
}

fn validate_png_prefix_ihdr(prefix: &[u8; 33]) -> Result<(u32, u32), RefuseReason> {
    if prefix[0..8] != PNG_SIGNATURE {
        return Err(RefuseReason::FlatNotPng);
    }
    let ihdr_len = u32::from_be_bytes(prefix[8..12].try_into().unwrap());
    if ihdr_len != 13 || &prefix[12..16] != b"IHDR" {
        return Err(RefuseReason::FlatNotPng);
    }
    let stored_crc = u32::from_be_bytes(prefix[29..33].try_into().unwrap());
    if crc32_ieee(&prefix[12..29]) != stored_crc {
        return Err(RefuseReason::FlatNotPng);
    }
    let width = u32::from_be_bytes(prefix[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(prefix[20..24].try_into().unwrap());
    if !is_plausible_dimensions(width, height) {
        return Err(RefuseReason::FlatImplausibleSize);
    }
    Ok((width, height))
}

/// Inserts the `szMk` binding chunk immediately after `IHDR` (before `IDAT`) in `png_bytes`.
pub fn insert_png_marks_chunk(
    png_bytes: &[u8],
    marks_sha256: &[u8; 32],
) -> Result<Vec<u8>, RefuseReason> {
    if png_bytes.len() < 33 + 12 {
        return Err(RefuseReason::FlatNotPng);
    }
    let prefix: &[u8; 33] = png_bytes[..33].try_into().unwrap();
    let _ = validate_png_prefix_ihdr(prefix)?;
    let chunk = encode_marks_chunk(marks_sha256);
    let mut out = Vec::with_capacity(png_bytes.len() + chunk.len());
    out.extend_from_slice(&png_bytes[..33]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&png_bytes[33..]);
    Ok(out)
}

/// Streams a PNG from `reader` into `writer`, injecting the `szMk` binding chunk immediately
/// after `IHDR` (before `IDAT`) in O(1) memory.
pub fn write_png_with_marks_chunk<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    marks_sha256: &[u8; 32],
) -> io::Result<()> {
    let mut prefix = [0u8; 33];
    reader.read_exact(&mut prefix)?;
    if validate_png_prefix_ihdr(&prefix).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "encoded flat image is not a valid PNG",
        ));
    }
    let chunk = encode_marks_chunk(marks_sha256);
    writer.write_all(&prefix)?;
    writer.write_all(&chunk)?;
    io::copy(reader, writer)?;
    Ok(())
}

/// Validates that `bytes` is a well-formed unedited PNG with exact dimensions `expected_dims`,
/// `IDAT`, trailing `IEND`, and NO `szMk` marks-binding chunk.
pub fn validate_clean_png_bytes(
    bytes: &[u8],
    expected_dims: (u32, u32),
    max_bytes: u64,
) -> Result<(), RefuseReason> {
    let file_len = bytes.len() as u64;
    if file_len > max_bytes {
        return Err(RefuseReason::FlatTooLarge);
    }
    if file_len < 8 + 25 + 12 + 12 {
        return Err(RefuseReason::FlatNotPng);
    }
    let prefix: &[u8; 33] = bytes[..33]
        .try_into()
        .map_err(|_| RefuseReason::FlatNotPng)?;
    let (width, height) = validate_png_prefix_ihdr(prefix)?;
    if (width, height) != expected_dims {
        return Err(RefuseReason::FlatImplausibleSize);
    }
    let mut pos = 33usize;
    let mut saw_idat = false;
    while pos < bytes.len() && (pos - 33) as u64 <= MAX_PRE_IDAT_SCAN_BYTES {
        let Some(after_hdr) = pos.checked_add(8) else {
            return Err(RefuseReason::FlatNotPng);
        };
        if after_hdr > bytes.len() {
            return Err(RefuseReason::FlatNotPng);
        }
        let chunk_len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let chunk_type: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
        let Some(next_pos) = after_hdr
            .checked_add(chunk_len)
            .and_then(|v| v.checked_add(4))
        else {
            return Err(RefuseReason::FlatNotPng);
        };
        if next_pos > bytes.len() {
            return Err(RefuseReason::FlatNotPng);
        }
        if chunk_type == FLAT_CHUNK_TYPE {
            return Err(RefuseReason::FlatNotPng);
        }
        if &chunk_type == b"IDAT" {
            if bytes.len().saturating_sub(next_pos) < 12 {
                return Err(RefuseReason::FlatNotPng);
            }
            saw_idat = true;
            break;
        }
        if &chunk_type == b"IEND" {
            return Err(RefuseReason::FlatNotPng);
        }
        pos = next_pos;
    }
    if !saw_idat {
        return Err(RefuseReason::FlatNotPng);
    }
    if bytes[bytes.len() - 12..] != PNG_IEND_CHUNK {
        return Err(RefuseReason::FlatNotPng);
    }
    Ok(())
}

/// Validates PNG structure, dimensions, trailing `IEND`, and pre-`IDAT` `szMk` binding chunk
/// from an in-memory buffer.
pub fn inspect_flat_png_bytes(
    bytes: &[u8],
    expected_dims: Option<(u32, u32)>,
    max_bytes: u64,
) -> Result<FlatPngInfo, RefuseReason> {
    let file_len = bytes.len() as u64;
    if file_len > max_bytes {
        return Err(RefuseReason::FlatTooLarge);
    }
    let mut cursor = io::Cursor::new(bytes);
    inspect_flat_png_stream(&mut cursor, file_len, expected_dims, max_bytes)
}

/// Validates PNG structure, dimensions, trailing `IEND`, and pre-`IDAT` `szMk` binding chunk
/// from a seekable reader without buffering `IDAT` pixel payloads.
pub fn inspect_flat_png_stream<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    expected_dims: Option<(u32, u32)>,
    max_bytes: u64,
) -> Result<FlatPngInfo, RefuseReason> {
    if file_len > max_bytes {
        return Err(RefuseReason::FlatTooLarge);
    }
    // Minimum PNG: 8B sig + 25B IHDR + 12B IDAT + 12B IEND.
    if file_len < 8 + 25 + 12 + 12 {
        return Err(RefuseReason::FlatNotPng);
    }

    let mut prefix = [0u8; 33];
    reader
        .read_exact(&mut prefix)
        .map_err(|_| RefuseReason::FlatNotPng)?;
    let (width, height) = validate_png_prefix_ihdr(&prefix)?;
    if let Some((ew, eh)) = expected_dims
        && (width, height) != (ew, eh)
    {
        return Err(RefuseReason::FlatImplausibleSize);
    }

    let mut pos = 33u64;
    let mut found_hash: Option<[u8; 32]> = None;
    let mut saw_idat = false;

    while pos < file_len && pos.saturating_sub(33) <= MAX_PRE_IDAT_SCAN_BYTES {
        let Some(after_hdr) = pos.checked_add(8) else {
            return Err(RefuseReason::FlatNotPng);
        };
        if after_hdr > file_len {
            return Err(RefuseReason::FlatNotPng);
        }
        let mut hdr = [0u8; 8];
        reader
            .read_exact(&mut hdr)
            .map_err(|_| RefuseReason::FlatNotPng)?;
        let chunk_len = u64::from(u32::from_be_bytes(hdr[0..4].try_into().unwrap()));
        let chunk_type: [u8; 4] = hdr[4..8].try_into().unwrap();
        let Some(next_pos) = after_hdr
            .checked_add(chunk_len)
            .and_then(|v| v.checked_add(4))
        else {
            return Err(RefuseReason::FlatNotPng);
        };
        if next_pos > file_len {
            return Err(RefuseReason::FlatNotPng);
        }

        if &chunk_type == b"IDAT" {
            if file_len.saturating_sub(next_pos) < 12 {
                return Err(RefuseReason::FlatNotPng);
            }
            saw_idat = true;
            break;
        }
        if &chunk_type == b"IEND" {
            return Err(RefuseReason::FlatNotPng);
        }

        if chunk_type == FLAT_CHUNK_TYPE {
            if chunk_len != 32 || found_hash.is_some() {
                return Err(RefuseReason::FlatMissingBinding);
            }
            let mut body_and_crc = [0u8; 40];
            body_and_crc[0..4].copy_from_slice(&FLAT_CHUNK_TYPE);
            reader
                .read_exact(&mut body_and_crc[4..40])
                .map_err(|_| RefuseReason::FlatNotPng)?;
            let stored_crc = u32::from_be_bytes(body_and_crc[36..40].try_into().unwrap());
            if crc32_ieee(&body_and_crc[0..36]) != stored_crc {
                return Err(RefuseReason::FlatMissingBinding);
            }
            let mut digest = [0u8; 32];
            digest.copy_from_slice(&body_and_crc[4..36]);
            found_hash = Some(digest);
        } else {
            reader
                .seek(SeekFrom::Start(next_pos))
                .map_err(|_| RefuseReason::FlatNotPng)?;
        }
        pos = next_pos;
    }

    if !saw_idat {
        return Err(RefuseReason::FlatNotPng);
    }
    let Some(marks_sha256) = found_hash else {
        return Err(RefuseReason::FlatMissingBinding);
    };

    // Verify trailing 12-byte IEND marker in O(1) seek.
    reader
        .seek(SeekFrom::Start(file_len - 12))
        .map_err(|_| RefuseReason::FlatNotPng)?;
    let mut tail = [0u8; 12];
    reader
        .read_exact(&mut tail)
        .map_err(|_| RefuseReason::FlatNotPng)?;
    if tail != PNG_IEND_CHUNK {
        return Err(RefuseReason::FlatNotPng);
    }

    Ok(FlatPngInfo {
        width,
        height,
        marks_sha256,
    })
}

fn validate_marks_read(
    key: CaptureKey,
    read: ReadOutcome,
) -> Result<Option<(Vec<u8>, MarksSummary)>, RefuseReason> {
    match read {
        ReadOutcome::NotFound => Ok(None),
        ReadOutcome::NotRegular | ReadOutcome::TooLarge | ReadOutcome::IoError => {
            Err(RefuseReason::MarksUnreadable)
        }
        ReadOutcome::Bytes(bytes) => match parse_marks_header(key, &bytes) {
            Ok(summary) if summary.is_empty => Ok(None),
            Ok(summary) => Ok(Some((bytes, summary))),
            Err(MarksError::UnknownVersion) => Err(RefuseReason::MarksUnknownVersion),
            Err(MarksError::Damaged | MarksError::KeyMismatch) => Err(RefuseReason::MarksDamaged),
        },
    }
}

/// Decides whether a History capture should be read from its original PNG, its validated flat
/// edited PNG, or refused.
///
/// Strict verification order: marks, flat header/binding, marks again (equal both times).
pub fn decide_capture<R: HistoryFileReader>(
    reader: &mut R,
    dir: &Path,
    key: CaptureKey,
    max_flat_bytes: u64,
) -> CaptureDecision {
    let pending_path = dir.join(key.permanent_pending_name());
    if reader.permanent_pending_exists(&pending_path) {
        return CaptureDecision::Refuse(RefuseReason::PermanentPending);
    }
    let marks_path = dir.join(key.marks_name());
    let flat_path = dir.join(key.flat_name());

    let (marks1, summary) = match validate_marks_read(key, reader.read_marks(&marks_path)) {
        Ok(None) => {
            if reader.permanent_pending_exists(&pending_path) {
                return CaptureDecision::Refuse(RefuseReason::PermanentPending);
            }
            // Confirm after the final marker probe that the original file still exists at its path.
            let orig_path = dir.join(key.original_name());
            return if reader.original_exists(&orig_path) {
                CaptureDecision::Original
            } else {
                CaptureDecision::Refuse(RefuseReason::OriginalMissing)
            };
        }
        Ok(Some(v)) => v,
        Err(reason) => return CaptureDecision::Refuse(reason),
    };
    let expected_hash = sha256(&marks1);
    let expected_dims = (summary.rendered_width, summary.rendered_height);

    let info = match reader.inspect_flat(&flat_path, expected_dims, max_flat_bytes) {
        FlatHeaderOutcome::NotFound => return CaptureDecision::Refuse(RefuseReason::FlatMissing),
        FlatHeaderOutcome::NotRegular => {
            return CaptureDecision::Refuse(RefuseReason::FlatNotRegular);
        }
        FlatHeaderOutcome::TooLarge => return CaptureDecision::Refuse(RefuseReason::FlatTooLarge),
        FlatHeaderOutcome::IoError => return CaptureDecision::Refuse(RefuseReason::FlatUnreadable),
        FlatHeaderOutcome::Invalid(reason) => return CaptureDecision::Refuse(reason),
        FlatHeaderOutcome::Valid(info) => info,
    };
    if info.marks_sha256 != expected_hash {
        return CaptureDecision::Refuse(RefuseReason::FlatHashMismatch);
    }

    if reader.permanent_pending_exists(&pending_path) {
        return CaptureDecision::Refuse(RefuseReason::PermanentPending);
    }
    match reader.read_marks(&marks_path) {
        ReadOutcome::Bytes(marks2) if marks2 == marks1 => CaptureDecision::Flat {
            path: flat_path,
            width: info.width,
            height: info.height,
            marks_sha256: info.marks_sha256,
        },
        _ => CaptureDecision::Refuse(RefuseReason::MarksChanged),
    }
}

/// Decides and returns the validated PNG bytes in one atomic `pending + marks -> png bytes -> pending + marks`
/// sequence (for both unedited originals and edited flats) so callers never decode a different
/// state than the one verified, and never read files while a permanent edit is pending.
pub fn decide_capture_with_bytes<R: HistoryFileReader>(
    reader: &mut R,
    dir: &Path,
    key: CaptureKey,
    max_flat_bytes: u64,
) -> CaptureBytesDecision {
    let pending_path = dir.join(key.permanent_pending_name());
    if reader.permanent_pending_exists(&pending_path) {
        return CaptureBytesDecision::Refuse(RefuseReason::PermanentPending);
    }
    let marks_path = dir.join(key.marks_name());
    let flat_path = dir.join(key.flat_name());

    let (marks1, summary) = match validate_marks_read(key, reader.read_marks(&marks_path)) {
        Ok(None) => {
            let orig_path = dir.join(key.original_name());
            let png_bytes = match reader.read_original_bytes(&orig_path, max_flat_bytes) {
                ReadOutcome::NotFound => {
                    return CaptureBytesDecision::Refuse(RefuseReason::OriginalMissing);
                }
                ReadOutcome::NotRegular => {
                    return CaptureBytesDecision::Refuse(RefuseReason::OriginalNotRegular);
                }
                ReadOutcome::TooLarge => {
                    return CaptureBytesDecision::Refuse(RefuseReason::OriginalTooLarge);
                }
                ReadOutcome::IoError => {
                    return CaptureBytesDecision::Refuse(RefuseReason::OriginalUnreadable);
                }
                ReadOutcome::Bytes(b) => b,
            };
            let marks2_ok = matches!(
                validate_marks_read(key, reader.read_marks(&marks_path)),
                Ok(None)
            );
            if !marks2_ok {
                return CaptureBytesDecision::Refuse(RefuseReason::MarksChanged);
            }
            if reader.permanent_pending_exists(&pending_path) {
                return CaptureBytesDecision::Refuse(RefuseReason::PermanentPending);
            }
            // Confirm after the final marker probe that the file read still exists at its path.
            // Permanent-edit cleanup deletes the old original BEFORE removing the marker, so
            // "marker absent + original still present" proves no overlapping replacement retired it.
            if !reader.original_exists(&orig_path) {
                return CaptureBytesDecision::Refuse(RefuseReason::OriginalUnreadable);
            }
            return CaptureBytesDecision::Original {
                path: orig_path,
                png_bytes,
            };
        }
        Ok(Some(v)) => v,
        Err(reason) => return CaptureBytesDecision::Refuse(reason),
    };
    let expected_hash = sha256(&marks1);
    let expected_dims = (summary.rendered_width, summary.rendered_height);

    let png_bytes = match reader.read_flat_bytes(&flat_path, max_flat_bytes) {
        ReadOutcome::NotFound => return CaptureBytesDecision::Refuse(RefuseReason::FlatMissing),
        ReadOutcome::NotRegular => {
            return CaptureBytesDecision::Refuse(RefuseReason::FlatNotRegular);
        }
        ReadOutcome::TooLarge => return CaptureBytesDecision::Refuse(RefuseReason::FlatTooLarge),
        ReadOutcome::IoError => return CaptureBytesDecision::Refuse(RefuseReason::FlatUnreadable),
        ReadOutcome::Bytes(b) => b,
    };
    let info = match inspect_flat_png_bytes(&png_bytes, Some(expected_dims), max_flat_bytes) {
        Ok(info) => info,
        Err(reason) => return CaptureBytesDecision::Refuse(reason),
    };
    if info.marks_sha256 != expected_hash {
        return CaptureBytesDecision::Refuse(RefuseReason::FlatHashMismatch);
    }

    if reader.permanent_pending_exists(&pending_path) {
        return CaptureBytesDecision::Refuse(RefuseReason::PermanentPending);
    }
    match reader.read_marks(&marks_path) {
        ReadOutcome::Bytes(marks2) if marks2 == marks1 => CaptureBytesDecision::Flat {
            path: flat_path,
            width: info.width,
            height: info.height,
            marks_sha256: info.marks_sha256,
            png_bytes,
        },
        _ => CaptureBytesDecision::Refuse(RefuseReason::MarksChanged),
    }
}

/// Cross-platform regular-file [`HistoryFileReader`] using non-following opens (`FILE_FLAG_OPEN_REPARSE_POINT`
/// with read/write/delete sharing on Windows; `symlink_metadata` + `is_file` check on Unix).
#[derive(Clone, Copy, Debug, Default)]
pub struct FsHistoryReader;

impl FsHistoryReader {
    fn open_regular(path: &Path) -> Result<(File, u64), ReadOutcome> {
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            const FILE_SHARE_WRITE: u32 = 0x0000_0002;
            const FILE_SHARE_DELETE: u32 = 0x0000_0004;
            OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(path)
        };
        #[cfg(not(windows))]
        let file = {
            let link_meta = std::fs::symlink_metadata(path).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    ReadOutcome::NotFound
                } else {
                    ReadOutcome::IoError
                }
            })?;
            if !link_meta.file_type().is_file() {
                return Err(ReadOutcome::NotRegular);
            }
            OpenOptions::new().read(true).open(path)
        };

        let file = file.map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                ReadOutcome::NotFound
            } else {
                ReadOutcome::IoError
            }
        })?;
        let meta = file.metadata().map_err(|_| ReadOutcome::IoError)?;
        #[cfg(windows)]
        let is_reg = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            meta.is_file() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
        };
        #[cfg(not(windows))]
        let is_reg = meta.is_file();

        if !is_reg {
            return Err(ReadOutcome::NotRegular);
        }
        Ok((file, meta.len()))
    }

    fn read_bounded(path: &Path, max_bytes: u64) -> ReadOutcome {
        let (file, initial_len) = match Self::open_regular(path) {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
        if initial_len > max_bytes {
            return ReadOutcome::TooLarge;
        }
        let mut bytes = Vec::with_capacity(usize::try_from(initial_len).unwrap_or(0));
        if file
            .take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .is_err()
        {
            return ReadOutcome::IoError;
        }
        if (bytes.len() as u64) > max_bytes {
            return ReadOutcome::TooLarge;
        }
        ReadOutcome::Bytes(bytes)
    }
}

impl HistoryFileReader for FsHistoryReader {
    fn read_marks(&mut self, path: &Path) -> ReadOutcome {
        Self::read_bounded(path, MAX_MARKS_BYTES)
    }

    fn inspect_flat(
        &mut self,
        path: &Path,
        expected_dims: (u32, u32),
        max_bytes: u64,
    ) -> FlatHeaderOutcome {
        let (mut file, file_len) = match Self::open_regular(path) {
            Ok(v) => v,
            Err(ReadOutcome::NotFound) => return FlatHeaderOutcome::NotFound,
            Err(ReadOutcome::NotRegular) => return FlatHeaderOutcome::NotRegular,
            Err(ReadOutcome::TooLarge) => return FlatHeaderOutcome::TooLarge,
            Err(ReadOutcome::IoError) | Err(ReadOutcome::Bytes(_)) => {
                return FlatHeaderOutcome::IoError;
            }
        };
        match inspect_flat_png_stream(&mut file, file_len, Some(expected_dims), max_bytes) {
            Ok(info) => FlatHeaderOutcome::Valid(info),
            Err(RefuseReason::FlatTooLarge) => FlatHeaderOutcome::TooLarge,
            Err(reason) => FlatHeaderOutcome::Invalid(reason),
        }
    }

    fn read_flat_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome {
        Self::read_bounded(path, max_bytes)
    }

    fn read_original_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome {
        Self::read_bounded(path, max_bytes)
    }

    fn permanent_pending_exists(&mut self, path: &Path) -> bool {
        !matches!(
            std::fs::symlink_metadata(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        )
    }

    fn original_exists(&mut self, path: &Path) -> bool {
        Self::open_regular(path).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs;

    fn sample_key() -> CaptureKey {
        CaptureKey {
            ticks: 133_800_000_000_000_000,
            width: 320,
            height: 200,
        }
    }

    type TestMark<'a> = (u8, u8, u8, i32, i32, i32, i32, &'a str);

    fn encode_test_marks(key: CaptureKey, marks: &[TestMark<'_>]) -> Vec<u8> {
        let mut bytes = MARKS_MAGIC.to_vec();
        bytes.extend(key.ticks.to_le_bytes());
        bytes.extend(0u64.to_le_bytes());
        bytes.extend(key.width.to_le_bytes());
        bytes.extend(key.height.to_le_bytes());
        bytes.extend((marks.len() as u32).to_le_bytes());
        for &(kind, color, width, ax, ay, bx, by, text) in marks {
            bytes.extend([kind, color, width]);
            for n in [ax, ay, bx, by, text.len() as i32] {
                bytes.extend(n.to_le_bytes());
            }
            bytes.extend(text.as_bytes());
        }
        bytes.extend(fnv1a_64(&bytes).to_le_bytes());
        bytes
    }

    fn build_minimal_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG_SIGNATURE);

        // IHDR
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32_ieee(&ihdr).to_be_bytes());

        // Minimal IDAT placeholder chunk
        let idat_payload = [0x78, 0x01, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01];
        let mut idat_body = Vec::with_capacity(4 + idat_payload.len());
        idat_body.extend_from_slice(b"IDAT");
        idat_body.extend_from_slice(&idat_payload);
        out.extend_from_slice(&(idat_payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&idat_body);
        out.extend_from_slice(&crc32_ieee(&idat_body).to_be_bytes());

        // IEND
        out.extend_from_slice(&PNG_IEND_CHUNK);
        out
    }

    struct MockReader {
        marks_reads: VecDeque<ReadOutcome>,
        flat_bytes: ReadOutcome,
        original_bytes: ReadOutcome,
    }

    impl MockReader {
        fn new(marks_reads: Vec<ReadOutcome>, flat_bytes: ReadOutcome) -> Self {
            Self {
                marks_reads: VecDeque::from(marks_reads),
                flat_bytes,
                original_bytes: ReadOutcome::Bytes(build_minimal_png(320, 200)),
            }
        }
    }

    impl HistoryFileReader for MockReader {
        fn read_marks(&mut self, _path: &Path) -> ReadOutcome {
            self.marks_reads
                .pop_front()
                .unwrap_or(ReadOutcome::NotFound)
        }

        fn inspect_flat(
            &mut self,
            _path: &Path,
            expected_dims: (u32, u32),
            max_bytes: u64,
        ) -> FlatHeaderOutcome {
            match &self.flat_bytes {
                ReadOutcome::NotFound => FlatHeaderOutcome::NotFound,
                ReadOutcome::NotRegular => FlatHeaderOutcome::NotRegular,
                ReadOutcome::TooLarge => FlatHeaderOutcome::TooLarge,
                ReadOutcome::IoError => FlatHeaderOutcome::IoError,
                ReadOutcome::Bytes(b) => {
                    match inspect_flat_png_bytes(b, Some(expected_dims), max_bytes) {
                        Ok(info) => FlatHeaderOutcome::Valid(info),
                        Err(RefuseReason::FlatTooLarge) => FlatHeaderOutcome::TooLarge,
                        Err(reason) => FlatHeaderOutcome::Invalid(reason),
                    }
                }
            }
        }

        fn read_flat_bytes(&mut self, _path: &Path, max_bytes: u64) -> ReadOutcome {
            match &self.flat_bytes {
                ReadOutcome::Bytes(b) if (b.len() as u64) > max_bytes => ReadOutcome::TooLarge,
                other => other.clone(),
            }
        }

        fn read_original_bytes(&mut self, _path: &Path, max_bytes: u64) -> ReadOutcome {
            match &self.original_bytes {
                ReadOutcome::Bytes(b) if (b.len() as u64) > max_bytes => ReadOutcome::TooLarge,
                other => other.clone(),
            }
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn decision_matrix_covers_all_required_states_and_refusals() {
        let key = sample_key();
        let dir = Path::new("virtual-history");
        let blur_marks = encode_test_marks(key, &[(5, 0, 1, 10, 10, 80, 50, "")]);
        let blur_hash = sha256(&blur_marks);
        let base_png = build_minimal_png(key.width, key.height);
        let valid_flat = insert_png_marks_chunk(&base_png, &blur_hash).unwrap();

        // 1. No marks -> Original
        {
            let mut r = MockReader::new(vec![ReadOutcome::NotFound], ReadOutcome::NotFound);
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Original
            );
        }

        // 2. Empty document (0 marks) -> Original
        {
            let empty_marks = encode_test_marks(key, &[]);
            let mut r =
                MockReader::new(vec![ReadOutcome::Bytes(empty_marks)], ReadOutcome::NotFound);
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Original
            );
        }

        // 3. Valid marks + valid flat -> Flat(path)
        {
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(valid_flat.clone()),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Flat {
                    path: dir.join(key.flat_name()),
                    width: key.width,
                    height: key.height,
                    marks_sha256: blur_hash,
                }
            );
        }

        // 3b. Valid cropped marks + matching cropped flat -> Flat with cropped dimensions
        {
            let crop_marks = encode_test_marks(key, &[(1, 0, 1, 10, 20, 109, 99, "")]);
            let crop_hash = sha256(&crop_marks);
            let crop_png = insert_png_marks_chunk(&build_minimal_png(100, 80), &crop_hash).unwrap();
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(crop_marks.clone()),
                    ReadOutcome::Bytes(crop_marks),
                ],
                ReadOutcome::Bytes(crop_png),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Flat {
                    path: dir.join(key.flat_name()),
                    width: 100,
                    height: 80,
                    marks_sha256: crop_hash,
                }
            );
        }

        // 4. Flat with wrong hash -> Refuse(FlatHashMismatch)
        {
            let wrong_hash = [0xAA; 32];
            let wrong_flat = insert_png_marks_chunk(&base_png, &wrong_hash).unwrap();
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(wrong_flat),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatHashMismatch)
            );
        }

        // 5. Flat missing -> Refuse(FlatMissing)
        {
            let mut r = MockReader::new(
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::NotFound,
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatMissing)
            );
        }

        // 6. Marks unknown version (SZM\x02) -> Refuse(MarksUnknownVersion)
        {
            let mut v2 = blur_marks.clone();
            v2[3] = 2;
            let mut r = MockReader::new(
                vec![ReadOutcome::Bytes(v2)],
                ReadOutcome::Bytes(valid_flat.clone()),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::MarksUnknownVersion)
            );
        }

        // 7. Marks damaged (flipped byte) -> Refuse(MarksDamaged)
        {
            let mut bad = blur_marks.clone();
            bad[12] ^= 0xff;
            let mut r = MockReader::new(
                vec![ReadOutcome::Bytes(bad)],
                ReadOutcome::Bytes(valid_flat.clone()),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::MarksDamaged)
            );
        }

        // 8. Marks changed between the two reads -> Refuse(MarksChanged)
        {
            let blur_marks_2 = encode_test_marks(key, &[(5, 0, 1, 15, 15, 95, 65, "")]);
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks_2),
                ],
                ReadOutcome::Bytes(valid_flat.clone()),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::MarksChanged)
            );
        }

        // 9. Flat is not a PNG -> Refuse(FlatNotPng)
        {
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(
                    b"not-a-png-file-at-all-padding-bytes-012345678901234567890123456789".to_vec(),
                ),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatNotPng)
            );
        }

        // 10. Flat too large -> Refuse(FlatTooLarge)
        {
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(valid_flat.clone()),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, (valid_flat.len() - 1) as u64),
                CaptureDecision::Refuse(RefuseReason::FlatTooLarge)
            );
        }

        // 11. Flat missing szMk chunk -> Refuse(FlatMissingBinding)
        {
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(base_png),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatMissingBinding)
            );
        }

        // 12. Flat not a regular file -> Refuse(FlatNotRegular)
        {
            let mut r = MockReader::new(
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::NotRegular,
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatNotRegular)
            );
        }

        // 13. Flat dimensions do not match marks expected dimensions -> Refuse(FlatImplausibleSize)
        {
            let wrong_dims =
                insert_png_marks_chunk(&build_minimal_png(123, 45), &blur_hash).unwrap();
            let mut r = MockReader::new(
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks),
                ],
                ReadOutcome::Bytes(wrong_dims),
            );
            assert_eq!(
                decide_capture(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::FlatImplausibleSize)
            );
        }
    }

    #[test]
    fn decide_capture_with_bytes_verifies_original_between_two_marks_reads_and_refuses_concurrent_edit()
     {
        let key = sample_key();
        let dir = Path::new("synthetic_history");
        let orig_png = build_minimal_png(key.width, key.height);
        let empty_marks = encode_test_marks(key, &[]);
        let blur_marks = encode_test_marks(key, &[(5, 0, 1, 10, 10, 90, 60, "")]);

        // Absent -> original bytes -> absent: Original with verified bytes.
        let mut r = MockReader {
            marks_reads: VecDeque::from([ReadOutcome::NotFound, ReadOutcome::NotFound]),
            flat_bytes: ReadOutcome::NotFound,
            original_bytes: ReadOutcome::Bytes(orig_png.clone()),
        };
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Original {
                path: dir.join(key.original_name()),
                png_bytes: orig_png.clone(),
            }
        );

        // Empty doc -> original bytes -> empty doc: Original with verified bytes.
        let mut r = MockReader {
            marks_reads: VecDeque::from([
                ReadOutcome::Bytes(empty_marks.clone()),
                ReadOutcome::Bytes(empty_marks),
            ]),
            flat_bytes: ReadOutcome::NotFound,
            original_bytes: ReadOutcome::Bytes(orig_png.clone()),
        };
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Original {
                path: dir.join(key.original_name()),
                png_bytes: orig_png.clone(),
            }
        );

        // Edit committed between the two marks reads (NotFound -> blur marks) -> Refuse(MarksChanged).
        let mut r = MockReader {
            marks_reads: VecDeque::from([ReadOutcome::NotFound, ReadOutcome::Bytes(blur_marks)]),
            flat_bytes: ReadOutcome::NotFound,
            original_bytes: ReadOutcome::Bytes(orig_png.clone()),
        };
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::MarksChanged)
        );

        // Marks became unreadable between reads -> Refuse(MarksChanged).
        let mut r = MockReader {
            marks_reads: VecDeque::from([ReadOutcome::NotFound, ReadOutcome::IoError]),
            flat_bytes: ReadOutcome::NotFound,
            original_bytes: ReadOutcome::Bytes(orig_png),
        };
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::MarksChanged)
        );
    }

    #[test]
    fn streaming_png_chunk_injection_and_fs_reader_round_trip() {
        let key = sample_key();
        let marks = encode_test_marks(key, &[(5, 0, 1, 5, 5, 60, 40, "")]);
        let hash = sha256(&marks);
        let base_png = build_minimal_png(key.width, key.height);

        let mut streamed = Vec::new();
        write_png_with_marks_chunk(&mut io::Cursor::new(&base_png), &mut streamed, &hash).unwrap();
        assert_eq!(streamed, insert_png_marks_chunk(&base_png, &hash).unwrap());

        let tmp = std::env::temp_dir().join(format!(
            "screenz_core_history_edits_{}_{}",
            std::process::id(),
            key.ticks
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join(key.marks_name()), &marks).unwrap();
        fs::write(tmp.join(key.flat_name()), &streamed).unwrap();

        let mut fs_reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut fs_reader, &tmp, key, MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: tmp.join(key.flat_name()),
                width: key.width,
                height: key.height,
                marks_sha256: hash,
            }
        );
        match decide_capture_with_bytes(&mut fs_reader, &tmp, key, MAX_FLAT_PNG_BYTES) {
            CaptureBytesDecision::Flat {
                width,
                height,
                png_bytes,
                ..
            } => {
                assert_eq!((width, height), (key.width, key.height));
                assert_eq!(png_bytes, streamed);
            }
            other => panic!("expected Flat with bytes, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hostile_png_chunks_and_truncated_files_are_rejected() {
        let key = sample_key();
        let marks = encode_test_marks(key, &[(5, 0, 1, 5, 5, 60, 40, "")]);
        let hash = sha256(&marks);
        let base_png = build_minimal_png(key.width, key.height);
        let valid_flat = insert_png_marks_chunk(&base_png, &hash).unwrap();
        let chunk = encode_marks_chunk(&hash);

        // 1. szMk placed AFTER IDAT (before IEND) -> rejected (FlatMissingBinding).
        let mut after_idat = Vec::new();
        after_idat.extend_from_slice(&base_png[..base_png.len() - 12]);
        after_idat.extend_from_slice(&chunk);
        after_idat.extend_from_slice(&PNG_IEND_CHUNK);
        assert_eq!(
            inspect_flat_png_bytes(
                &after_idat,
                Some((key.width, key.height)),
                MAX_FLAT_PNG_BYTES
            ),
            Err(RefuseReason::FlatMissingBinding)
        );

        // 2. Duplicate szMk chunks before IDAT -> rejected (FlatMissingBinding).
        let mut dup_chunk = Vec::new();
        dup_chunk.extend_from_slice(&base_png[..33]);
        dup_chunk.extend_from_slice(&chunk);
        dup_chunk.extend_from_slice(&chunk);
        dup_chunk.extend_from_slice(&base_png[33..]);
        assert_eq!(
            inspect_flat_png_bytes(
                &dup_chunk,
                Some((key.width, key.height)),
                MAX_FLAT_PNG_BYTES
            ),
            Err(RefuseReason::FlatMissingBinding)
        );

        // 3. Wrong CRC on szMk chunk -> rejected (FlatMissingBinding).
        let mut bad_crc = valid_flat.clone();
        bad_crc[33 + 40] ^= 0xff;
        assert_eq!(
            inspect_flat_png_bytes(&bad_crc, Some((key.width, key.height)), MAX_FLAT_PNG_BYTES),
            Err(RefuseReason::FlatMissingBinding)
        );

        // 4. Chunk length past end of file -> rejected (FlatNotPng).
        let mut len_past_end = base_png[..33].to_vec();
        len_past_end.extend_from_slice(&500u32.to_be_bytes());
        len_past_end.extend_from_slice(b"tEXt");
        len_past_end.extend_from_slice(&[0u8; 32]);
        assert_eq!(
            inspect_flat_png_bytes(
                &len_past_end,
                Some((key.width, key.height)),
                MAX_FLAT_PNG_BYTES
            ),
            Err(RefuseReason::FlatNotPng)
        );

        // 5. Chunk length near 2^32 (overflow attack) -> rejected (FlatNotPng).
        for huge_len in [u32::MAX, u32::MAX - 3, 0xFFFF_FFF0] {
            let mut huge = base_png[..33].to_vec();
            huge.extend_from_slice(&huge_len.to_be_bytes());
            huge.extend_from_slice(b"tEXt");
            huge.extend_from_slice(&[0u8; 40]);
            assert_eq!(
                inspect_flat_png_bytes(&huge, Some((key.width, key.height)), MAX_FLAT_PNG_BYTES),
                Err(RefuseReason::FlatNotPng)
            );
        }

        // 6. Cut / truncated files at various offsets -> rejected (FlatNotPng).
        for cut_len in [
            0usize,
            7,
            20,
            32,
            33 + 10,
            valid_flat.len() - 1,
            valid_flat.len() - 12,
        ] {
            assert_eq!(
                inspect_flat_png_bytes(
                    &valid_flat[..cut_len],
                    Some((key.width, key.height)),
                    MAX_FLAT_PNG_BYTES
                ),
                Err(RefuseReason::FlatNotPng),
                "cut length {cut_len} must be rejected"
            );
        }
    }

    #[test]
    fn decide_capture_with_bytes_covers_full_refusal_matrix_including_unreadable_and_oversized_marks()
     {
        let key = sample_key();
        let dir = Path::new("synthetic_history");
        let blur_marks = encode_test_marks(key, &[(5, 0, 1, 10, 10, 90, 60, "")]);
        let blur_marks_2 = encode_test_marks(key, &[(5, 0, 1, 15, 15, 95, 65, "")]);
        let blur_hash = sha256(&blur_marks);
        let base_png = build_minimal_png(key.width, key.height);
        let valid_flat = insert_png_marks_chunk(&base_png, &blur_hash).unwrap();

        // Unreadable marks (IoError, NotRegular, TooLarge) -> MarksUnreadable + no "try again".
        for outcome in [
            ReadOutcome::IoError,
            ReadOutcome::NotRegular,
            ReadOutcome::TooLarge,
        ] {
            let mut r = MockReader::new(vec![outcome], ReadOutcome::Bytes(valid_flat.clone()));
            let d = decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES);
            assert_eq!(
                d,
                CaptureBytesDecision::Refuse(RefuseReason::MarksUnreadable)
            );
            assert_eq!(
                RefuseReason::MarksUnreadable.message(),
                EDITS_UNREADABLE_MESSAGE
            );
            assert!(
                !EDITS_UNREADABLE_MESSAGE
                    .to_ascii_lowercase()
                    .contains("try again")
            );
        }

        // Marks unknown version -> MarksUnknownVersion.
        let mut v2 = blur_marks.clone();
        v2[3] = 2;
        let mut r = MockReader::new(
            vec![ReadOutcome::Bytes(v2)],
            ReadOutcome::Bytes(valid_flat.clone()),
        );
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::MarksUnknownVersion)
        );
        assert_eq!(
            RefuseReason::MarksUnknownVersion.message(),
            EDITS_UNREADABLE_MESSAGE
        );

        // Marks damaged -> MarksDamaged.
        let mut bad = blur_marks.clone();
        bad[12] ^= 0xff;
        let mut r = MockReader::new(
            vec![ReadOutcome::Bytes(bad)],
            ReadOutcome::Bytes(valid_flat.clone()),
        );
        assert_eq!(
            decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::MarksDamaged)
        );
        assert_eq!(
            RefuseReason::MarksDamaged.message(),
            EDITS_UNREADABLE_MESSAGE
        );

        // Flat missing / not regular / too large / io error / not png / missing binding / wrong hash / changed.
        let cases: Vec<(Vec<ReadOutcome>, ReadOutcome, u64, RefuseReason)> = vec![
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::NotFound,
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatMissing,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::NotRegular,
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatNotRegular,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::TooLarge,
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatTooLarge,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::IoError,
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatUnreadable,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::Bytes(
                    b"not-a-png-padding-0123456789012345678901234567890123456789".to_vec(),
                ),
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatNotPng,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::Bytes(base_png.clone()),
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatMissingBinding,
            ),
            (
                vec![ReadOutcome::Bytes(blur_marks.clone())],
                ReadOutcome::Bytes(insert_png_marks_chunk(&base_png, &[0xAB; 32]).unwrap()),
                MAX_FLAT_PNG_BYTES,
                RefuseReason::FlatHashMismatch,
            ),
            (
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks_2),
                ],
                ReadOutcome::Bytes(valid_flat.clone()),
                MAX_FLAT_PNG_BYTES,
                RefuseReason::MarksChanged,
            ),
            (
                vec![
                    ReadOutcome::Bytes(blur_marks.clone()),
                    ReadOutcome::Bytes(blur_marks.clone()),
                ],
                ReadOutcome::Bytes(valid_flat.clone()),
                (valid_flat.len() - 1) as u64,
                RefuseReason::FlatTooLarge,
            ),
        ];
        for (marks_seq, flat_out, cap, expected) in cases {
            let mut r = MockReader::new(marks_seq, flat_out);
            assert_eq!(
                decide_capture_with_bytes(&mut r, dir, key, cap),
                CaptureBytesDecision::Refuse(expected)
            );
        }
        assert_eq!(
            RefuseReason::FlatMissing.message(),
            EDITS_NOT_PREPARED_MESSAGE
        );

        // Unedited capture original read failures use CAPTURE_UNREADABLE_CODE and message.
        for reason in [
            RefuseReason::OriginalMissing,
            RefuseReason::OriginalNotRegular,
            RefuseReason::OriginalTooLarge,
            RefuseReason::OriginalUnreadable,
        ] {
            assert!(!reason.is_edit_related());
            assert_eq!(reason.code(), CAPTURE_UNREADABLE_CODE);
            assert_eq!(reason.message(), CAPTURE_UNREADABLE_MESSAGE);
        }
        let orig_cases = [
            (ReadOutcome::NotFound, RefuseReason::OriginalMissing),
            (ReadOutcome::NotRegular, RefuseReason::OriginalNotRegular),
            (ReadOutcome::TooLarge, RefuseReason::OriginalTooLarge),
            (ReadOutcome::IoError, RefuseReason::OriginalUnreadable),
        ];
        for (orig_out, expected) in orig_cases {
            let mut r = MockReader::new(vec![ReadOutcome::NotFound], ReadOutcome::NotFound);
            r.original_bytes = orig_out;
            let dec = decide_capture_with_bytes(&mut r, dir, key, MAX_FLAT_PNG_BYTES);
            assert_eq!(dec, CaptureBytesDecision::Refuse(expected));
        }

        // Real filesystem check: marks file larger than MAX_MARKS_BYTES (1 MiB + 1) -> MarksUnreadable.
        let tmp = std::env::temp_dir().join(format!(
            "screenz_core_oversized_marks_{}_{}",
            std::process::id(),
            key.ticks
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mut oversized = vec![0u8; (MAX_MARKS_BYTES as usize) + 1];
        oversized[..4].copy_from_slice(MARKS_MAGIC);
        fs::write(tmp.join(key.marks_name()), &oversized).unwrap();
        fs::write(tmp.join(key.flat_name()), &valid_flat).unwrap();
        let mut fs_reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut fs_reader, &tmp, key, MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::MarksUnreadable)
        );
        assert_eq!(
            decide_capture_with_bytes(&mut fs_reader, &tmp, key, MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::MarksUnreadable)
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn permanent_pending_record_round_trips_rejects_hostile_names_and_blocks_readers() {
        let old_key = sample_key();
        let new_key = CaptureKey {
            ticks: old_key.ticks,
            width: 160,
            height: 100,
        };
        assert_eq!(
            old_key.permanent_pending_name(),
            new_key.permanent_pending_name()
        );
        assert_eq!(
            parse_permanent_pending_name(&old_key.permanent_pending_name()),
            Some(old_key.ticks)
        );
        assert_eq!(
            parse_permanent_pending_name("permanent-pending-123.v1"),
            None
        );

        let rec = PermanentPendingRecord {
            old_key,
            new_key,
            part_name: Some(format!("{}.1234.7.part", new_key.original_name())),
            new_len: 1234,
            new_sha256: [0xab; 32],
            needs_thumb: true,
            needs_agent_cleanup: true,
            needs_share_rebind: false,
        };
        let encoded = rec.encode();
        let decoded = PermanentPendingRecord::decode(old_key.ticks, &encoded).unwrap();
        assert_eq!(decoded, rec);

        // Truncated record missing trailing `end` line must be rejected (fail closed).
        let text = String::from_utf8(encoded.clone()).unwrap();
        let without_end = text.strip_suffix("end\n").unwrap();
        assert!(PermanentPendingRecord::decode(old_key.ticks, without_end.as_bytes()).is_none());

        // Hostile / foreign / traversal part names and extra lines after `end` must be rejected.
        let mut hostile_part = rec.clone();
        hostile_part.part_name = Some("..\\other.png.1.1.part".into());
        assert!(PermanentPendingRecord::decode(old_key.ticks, &hostile_part.encode()).is_none());
        let with_trailing = format!("{text}extra=1\n");
        assert!(PermanentPendingRecord::decode(old_key.ticks, with_trailing.as_bytes()).is_none());

        // Pure recovery decision table: verify every single row.
        use NewFileState as N;
        use ProbeState as P;
        use RecoveryDecision as D;
        for nf in [N::MatchesHash, N::DiffersHash, N::NotFound, N::Error] {
            for pf in [P::Present, P::NotFound, P::Error] {
                for of in [P::Present, P::NotFound, P::Error] {
                    // Row 1: part_name = None -> Committed unconditionally.
                    assert_eq!(decide_permanent_recovery(false, nf, pf, of), D::Committed);
                }
            }
        }
        // Row 2: part_name = Some + MatchesHash -> Committed regardless of part/old probes.
        for pf in [P::Present, P::NotFound, P::Error] {
            for of in [P::Present, P::NotFound, P::Error] {
                assert_eq!(
                    decide_permanent_recovery(true, N::MatchesHash, pf, of),
                    D::Committed
                );
            }
        }
        // Row 3: part_name = Some + new_file Error -> UnknownKeepMarker regardless of part/old probes.
        for pf in [P::Present, P::NotFound, P::Error] {
            for of in [P::Present, P::NotFound, P::Error] {
                assert_eq!(
                    decide_permanent_recovery(true, N::Error, pf, of),
                    D::UnknownKeepMarker
                );
            }
        }
        // Row 4, Row 5 & Row 6 (all-NotFound cleanup): part_name = Some + NotFound/DiffersHash.
        for nf in [N::NotFound, N::DiffersHash] {
            for pf in [P::Present, P::NotFound, P::Error] {
                for of in [P::Present, P::NotFound, P::Error] {
                    let expected = if nf == N::NotFound && pf == P::NotFound && of == P::NotFound {
                        D::Committed
                    } else if pf == P::Present || of == P::Present {
                        D::NotCommittedRollback
                    } else {
                        D::UnknownKeepMarker
                    };
                    assert_eq!(decide_permanent_recovery(true, nf, pf, of), expected);
                }
            }
        }

        // Real filesystem reader refuses both old_key and new_key when permanent-pending marker exists.
        let tmp = std::env::temp_dir().join(format!(
            "screenz_core_perm_pending_{}_{}",
            std::process::id(),
            old_key.ticks
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let clean_png = build_minimal_png(new_key.width, new_key.height);
        assert!(
            validate_clean_png_bytes(
                &clean_png,
                (new_key.width, new_key.height),
                MAX_FLAT_PNG_BYTES
            )
            .is_ok()
        );
        let with_szmk = insert_png_marks_chunk(&clean_png, &[0x11; 32]).unwrap();
        assert_eq!(
            validate_clean_png_bytes(
                &with_szmk,
                (new_key.width, new_key.height),
                MAX_FLAT_PNG_BYTES
            ),
            Err(RefuseReason::FlatNotPng)
        );
        fs::write(tmp.join(old_key.original_name()), &clean_png).unwrap();
        fs::write(tmp.join(new_key.original_name()), &clean_png).unwrap();
        fs::write(tmp.join(old_key.permanent_pending_name()), &encoded).unwrap();

        let mut fs_reader = FsHistoryReader;
        for k in [old_key, new_key] {
            assert_eq!(
                decide_capture(&mut fs_reader, &tmp, k, MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::PermanentPending)
            );
            assert_eq!(
                decide_capture_with_bytes(&mut fs_reader, &tmp, k, MAX_FLAT_PNG_BYTES),
                CaptureBytesDecision::Refuse(RefuseReason::PermanentPending)
            );
        }
        assert!(RefuseReason::PermanentPending.is_edit_related());
        assert_eq!(RefuseReason::PermanentPending.code(), EDITS_NOT_READY_CODE);
        assert_eq!(
            RefuseReason::PermanentPending.message(),
            EDITS_NOT_READY_MESSAGE
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn t_g_overlapping_reader_schedule_never_returns_old_original_bytes() {
        // Reproduces the exact H2 interleaving:
        // 1. Reader probes marker -> absent.
        // 2. Permanent job runs: writes marker, commits new_key, deletes old marks.
        // 3. Reader reads marks1 -> NotFound, reads old original bytes.
        // 4. Permanent job finishes: deletes old original, removes marker.
        // 5. Reader checks marks2 (NotFound), probes marker (absent), checks original_exists (FALSE!).
        // Result MUST be Refuse(OriginalUnreadable), never Original with old bytes!
        struct OverlappingJobReader {
            old_bytes: Vec<u8>,
            step: usize,
            marker_present: bool,
            marks_present: bool,
            old_original_present: bool,
        }
        impl HistoryFileReader for OverlappingJobReader {
            fn read_marks(&mut self, _path: &Path) -> ReadOutcome {
                self.step += 1;
                if self.marks_present {
                    ReadOutcome::Bytes(vec![1, 2, 3])
                } else {
                    ReadOutcome::NotFound
                }
            }
            fn inspect_flat(
                &mut self,
                _path: &Path,
                _dims: (u32, u32),
                _max: u64,
            ) -> FlatHeaderOutcome {
                FlatHeaderOutcome::NotFound
            }
            fn read_flat_bytes(&mut self, _path: &Path, _max: u64) -> ReadOutcome {
                ReadOutcome::NotFound
            }
            fn read_original_bytes(&mut self, _path: &Path, _max: u64) -> ReadOutcome {
                let bytes = self.old_bytes.clone();
                // Permanent job completes between reading old bytes and final reader checks:
                // deletes old original first, then removes pending marker.
                self.old_original_present = false;
                self.marker_present = false;
                ReadOutcome::Bytes(bytes)
            }
            fn permanent_pending_exists(&mut self, _path: &Path) -> bool {
                let res = self.marker_present;
                if self.step == 0 {
                    // After first probe returns false, job writes marker, commits, and deletes marks.
                    self.marker_present = true;
                    self.marks_present = false;
                }
                res
            }
            fn original_exists(&mut self, _path: &Path) -> bool {
                self.old_original_present
            }
        }

        let key = sample_key();
        let dir = Path::new("fake_history");
        let mut reader = OverlappingJobReader {
            old_bytes: b"OLD_UNREDACTED_BYTES".to_vec(),
            step: 0,
            marker_present: false,
            marks_present: true,
            old_original_present: true,
        };
        let decision = decide_capture_with_bytes(&mut reader, dir, key, MAX_FLAT_PNG_BYTES);
        assert_eq!(
            decision,
            CaptureBytesDecision::Refuse(RefuseReason::OriginalUnreadable)
        );
        // Same check for decide_capture (metadata-only path):
        struct OverlappingMetaReader {
            probed_marker: usize,
            old_original_present: bool,
        }
        impl HistoryFileReader for OverlappingMetaReader {
            fn read_marks(&mut self, _path: &Path) -> ReadOutcome {
                self.old_original_present = false;
                ReadOutcome::NotFound
            }
            fn inspect_flat(
                &mut self,
                _path: &Path,
                _dims: (u32, u32),
                _max: u64,
            ) -> FlatHeaderOutcome {
                FlatHeaderOutcome::NotFound
            }
            fn read_flat_bytes(&mut self, _path: &Path, _max: u64) -> ReadOutcome {
                ReadOutcome::NotFound
            }
            fn read_original_bytes(&mut self, _path: &Path, _max: u64) -> ReadOutcome {
                ReadOutcome::NotFound
            }
            fn permanent_pending_exists(&mut self, _path: &Path) -> bool {
                self.probed_marker += 1;
                false
            }
            fn original_exists(&mut self, _path: &Path) -> bool {
                self.old_original_present
            }
        }
        let mut meta_reader = OverlappingMetaReader {
            probed_marker: 0,
            old_original_present: true,
        };
        assert_eq!(
            decide_capture(&mut meta_reader, dir, key, MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::OriginalMissing)
        );
    }
}
