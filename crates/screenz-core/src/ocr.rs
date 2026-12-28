//! Platform-independent OCR tiling, seam joining, sidecar serialization, and search matching.

/// Default maximum tile dimension in pixels (capped by `OcrEngine::MaxImageDimension`).
pub const DEFAULT_TILE_DIM: u32 = 2048;
/// Default horizontal overlap between adjacent tiles in pixels.
pub const DEFAULT_OVERLAP_X: u32 = 384;
/// Default vertical overlap between adjacent tiles in pixels.
pub const DEFAULT_OVERLAP_Y: u32 = 192;
/// Minimum distance in pixels from an internal tile seam to keep a word (avoids clipped edge fragments).
pub const CLIP_MARGIN: f32 = 4.0;
/// Minimum intersection-over-min-area ratio to treat two words from overlapping tiles as duplicates.
pub const DEDUP_OVERLAP_THRESHOLD: f32 = 0.45;
/// Small captures at or below this dimension in both axes are 2x upscaled for small 96-DPI text.
pub const UPSCALE_MAX_DIM: u32 = 1024;
/// Minimum image dimension to attempt 2x upscaling.
pub const UPSCALE_MIN_DIM: u32 = 16;

/// Maximum serialized `.ocr` sidecar size in bytes (2 MiB).
pub const MAX_OCR_FILE_BYTES: usize = 2 << 20;
/// Maximum UTF-8 text payload size in bytes (512 KiB).
pub const MAX_OCR_TEXT_BYTES: usize = 512 << 10;
/// Maximum stored word entries per capture.
pub const MAX_OCR_WORDS: usize = 50_000;

/// Binary magic header (`SZO` + version 1).
pub const OCR_FORMAT_MAGIC: &[u8; 4] = b"SZO\x01";
/// Header flag bit indicating the capture hit its per-capture budget and was read in part.
pub const FLAG_PARTIAL: u32 = 1;
/// Header flag bit indicating OCR failed (or was skipped after a prior crash) for this capture.
pub const FLAG_FAILED: u32 = 1 << 1;
const KNOWN_FLAGS: u32 = FLAG_PARTIAL | FLAG_FAILED;

const HEADER_BYTES: usize = 4 + 8 + 4 + 4 + 4 + 4 + 4; // 32 bytes
const WORD_ENTRY_BYTES: usize = 6 * 4; // 24 bytes
const CHECKSUM_BYTES: usize = 8;

/// Tile geometry configuration for 2D tiled OCR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileConfig {
    pub tile_w: u32,
    pub tile_h: u32,
    pub overlap_x: u32,
    pub overlap_y: u32,
}

impl Default for TileConfig {
    fn default() -> Self {
        Self {
            tile_w: DEFAULT_TILE_DIM,
            tile_h: DEFAULT_TILE_DIM,
            overlap_x: DEFAULT_OVERLAP_X,
            overlap_y: DEFAULT_OVERLAP_Y,
        }
    }
}

impl TileConfig {
    /// Builds a tile configuration bounded by the platform's reported `MaxImageDimension`.
    pub fn for_max_dimension(max_dim: u32) -> Self {
        let dim = max_dim.clamp(64, DEFAULT_TILE_DIM);
        Self {
            tile_w: dim,
            tile_h: dim,
            overlap_x: DEFAULT_OVERLAP_X.min(dim / 3),
            overlap_y: DEFAULT_OVERLAP_Y.min(dim / 3),
        }
    }
}

/// Returns `true` when 2x upscaling should be applied before OCR.
/// Lab measurements showed 2x bilinear upscaling measurably improves small 96-DPI UI text
/// (e.g. 9pt@96 +9.7 pp recall, compact 100%-scale windows) while fitting in a single tile.
pub fn should_upscale_2x(width: u32, height: u32, max_dim: u32) -> bool {
    let limit = max_dim.min(DEFAULT_TILE_DIM);
    (UPSCALE_MIN_DIM..=UPSCALE_MAX_DIM).contains(&width)
        && (UPSCALE_MIN_DIM..=UPSCALE_MAX_DIM).contains(&height)
        && width.saturating_mul(2) <= limit
        && height.saturating_mul(2) <= limit
}

/// One tile rectangle in image pixel coordinates, with flags for internal tile seams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub has_left_seam: bool,
    pub has_right_seam: bool,
    pub has_top_seam: bool,
    pub has_bottom_seam: bool,
}

/// Splits a 1D span `[0, total)` into overlapping ranges `[start, end)` of at most `tile` length.
pub fn axis_tiles(total: u32, tile: u32, overlap: u32) -> Vec<(u32, u32)> {
    if total == 0 || tile == 0 {
        return Vec::new();
    }
    if total <= tile {
        return vec![(0, total)];
    }
    let step = tile.saturating_sub(overlap).max(1);
    let mut ranges = Vec::new();
    let mut start = 0u32;
    loop {
        let end = start.saturating_add(tile).min(total);
        if end == total && end > tile {
            let adj_start = total - tile;
            if ranges.last().map(|r: &(u32, u32)| r.0) != Some(adj_start) {
                ranges.push((adj_start, total));
            }
            break;
        }
        ranges.push((start, end));
        if end == total {
            break;
        }
        start = start.saturating_add(step);
    }
    ranges
}

/// Plans 2D overlapping tiles top-to-bottom, left-to-right.
pub fn plan_tiles(img_w: u32, img_h: u32, cfg: TileConfig) -> Vec<Tile> {
    let xs = axis_tiles(img_w, cfg.tile_w, cfg.overlap_x);
    let ys = axis_tiles(img_h, cfg.tile_h, cfg.overlap_y);
    let mut tiles = Vec::with_capacity(xs.len().saturating_mul(ys.len()));
    for &(y0, y1) in &ys {
        let has_top_seam = y0 > 0;
        let has_bottom_seam = y1 < img_h;
        for &(x0, x1) in &xs {
            tiles.push(Tile {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
                has_left_seam: x0 > 0,
                has_right_seam: x1 < img_w,
                has_top_seam,
                has_bottom_seam,
            });
        }
    }
    tiles
}

/// A word recognized within a single tile, in tile-local image pixel coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct RawTileWord {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug)]
struct MergedWord {
    text: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    edge_margin: f32,
}

fn overlap_ratio_min(a: &MergedWord, b: &MergedWord) -> f32 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let inter = (x1 - x0) * (y1 - y0);
    let min_area = (a.w * a.h).min(b.w * b.h).max(1.0);
    inter / min_area
}

/// Incrementally merges words across overlapping tiles, preserving clipped seam fragments
/// only when no unclipped word overlaps them, and deduplicating overlap copies (including
/// 1-vs-2 split words) while keeping the copy farthest from any internal seam.
#[derive(Default, Debug)]
pub struct TileMerger {
    kept: Vec<MergedWord>,
    clipped: Vec<MergedWord>,
    pub raw_word_count: usize,
    pub dropped_edge_clips: usize,
    pub deduped_overlaps: usize,
}

fn insert_dedup(list: &mut Vec<MergedWord>, cand: MergedWord, dedup_counter: &mut usize) {
    let mut matched: Vec<usize> = Vec::new();
    for (idx, existing) in list.iter().enumerate() {
        if existing.y + existing.h + 200.0 < cand.y || cand.y + cand.h + 200.0 < existing.y {
            continue;
        }
        if overlap_ratio_min(existing, &cand) >= DEDUP_OVERLAP_THRESHOLD {
            matched.push(idx);
        }
    }
    if matched.is_empty() {
        list.push(cand);
        return;
    }
    *dedup_counter += 1;
    let replace = if matched.len() > 1 {
        // Candidate spans multiple already-stored split fragments; keep the unified word.
        true
    } else {
        let existing = &list[matched[0]];
        if cand.w < existing.w * 0.75 && existing.edge_margin >= CLIP_MARGIN {
            // Never overwrite an intact wider word with a smaller split piece (would drop the other half).
            false
        } else if existing.w < cand.w * 0.75 && cand.edge_margin >= CLIP_MARGIN {
            true
        } else {
            cand.edge_margin > existing.edge_margin
                || (cand.edge_margin == existing.edge_margin
                    && (cand.w > existing.w
                        || (cand.w == existing.w && cand.text.len() > existing.text.len())))
        }
    };
    if replace {
        for idx in matched.into_iter().rev() {
            list.remove(idx);
        }
        list.push(cand);
    }
}

impl TileMerger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_tile_words(&mut self, tile: Tile, words: impl IntoIterator<Item = RawTileWord>) {
        for word in words {
            self.raw_word_count += 1;
            let text = sanitize_word(&word.text);
            if text.is_empty()
                || !word.x.is_finite()
                || !word.y.is_finite()
                || !word.w.is_finite()
                || !word.h.is_finite()
                || word.w <= 0.0
                || word.h <= 0.0
            {
                continue;
            }
            let mut min_seam_dist = f32::INFINITY;
            if tile.has_left_seam {
                min_seam_dist = min_seam_dist.min(word.x);
            }
            if tile.has_right_seam {
                min_seam_dist = min_seam_dist.min(tile.w as f32 - (word.x + word.w));
            }
            if tile.has_top_seam {
                min_seam_dist = min_seam_dist.min(word.y);
            }
            if tile.has_bottom_seam {
                min_seam_dist = min_seam_dist.min(tile.h as f32 - (word.y + word.h));
            }
            let cand = MergedWord {
                text,
                x: tile.x as f32 + word.x,
                y: tile.y as f32 + word.y,
                w: word.w,
                h: word.h,
                edge_margin: min_seam_dist,
            };
            if min_seam_dist < CLIP_MARGIN {
                self.dropped_edge_clips += 1;
                self.clipped.push(cand);
                continue;
            }
            insert_dedup(&mut self.kept, cand, &mut self.deduped_overlaps);
        }
    }

    /// Groups merged words into reading lines, builds the UTF-8 document text and word table,
    /// and enforces size limits (marking `partial = true` if truncated).
    pub fn finish(mut self, img_w: u32, img_h: u32, mut partial: bool) -> OcrDocument {
        // Promote seam-clipped fragments (e.g., words wider than the tile overlap) only when no
        // unclipped word in `self.kept` overlaps them, preferring wider fragments first.
        self.clipped.sort_by(|a, b| {
            b.w.total_cmp(&a.w)
                .then_with(|| b.edge_margin.total_cmp(&a.edge_margin))
        });
        let mut fallback_kept: Vec<MergedWord> = Vec::new();
        for frag in self.clipped {
            let covered_by_kept = self
                .kept
                .iter()
                .any(|k| overlap_ratio_min(k, &frag) >= DEDUP_OVERLAP_THRESHOLD);
            if !covered_by_kept {
                insert_dedup(&mut fallback_kept, frag, &mut self.deduped_overlaps);
            }
        }
        self.kept.extend(fallback_kept);

        self.kept
            .sort_by(|a, b| (a.y + a.h * 0.5).total_cmp(&(b.y + b.h * 0.5)));
        let mut lines: Vec<Vec<MergedWord>> = Vec::new();
        for w in self.kept {
            let cy = w.y + w.h * 0.5;
            if let Some(last_line) = lines.last_mut() {
                let ref_w = &last_line[0];
                let ref_cy = ref_w.y + ref_w.h * 0.5;
                let tol = ref_w.h.max(w.h) * 0.55;
                if (cy - ref_cy).abs() <= tol {
                    last_line.push(w);
                    continue;
                }
            }
            lines.push(vec![w]);
        }

        let mut text = String::new();
        let mut words = Vec::new();
        let max_w = img_w.max(1);
        let max_h = img_h.max(1);

        'outer: for (li, mut line) in lines.into_iter().enumerate() {
            line.sort_by(|a, b| a.x.total_cmp(&b.x));
            for (wi, w) in line.into_iter().enumerate() {
                let sep = if li > 0 && wi == 0 {
                    "\n"
                } else if wi > 0 {
                    " "
                } else {
                    ""
                };
                if words.len() >= MAX_OCR_WORDS
                    || text.len() + sep.len() + w.text.len() > MAX_OCR_TEXT_BYTES
                {
                    partial = true;
                    break 'outer;
                }
                text.push_str(sep);
                let off = text.len() as u32;
                let len = w.text.len() as u32;
                text.push_str(&w.text);

                let x = (w.x.round().max(0.0) as u32).min(max_w - 1);
                let y = (w.y.round().max(0.0) as u32).min(max_h - 1);
                let bw = (w.w.round().max(1.0) as u32).min(max_w - x).max(1);
                let bh = (w.h.round().max(1.0) as u32).min(max_h - y).max(1);
                words.push(OcrWord {
                    x,
                    y,
                    w: bw,
                    h: bh,
                    text_off: off,
                    text_len: len,
                });
            }
        }

        OcrDocument {
            width: img_w,
            height: img_h,
            partial,
            failed: false,
            text,
            words,
        }
    }
}

fn sanitize_word(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|&c| c != '\0' && c != '\r' && c != '\n')
        .collect()
}

/// Stored word box with byte slice `[text_off..text_off + text_len]` into `OcrDocument::text`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcrWord {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub text_off: u32,
    pub text_len: u32,
}

/// Recognized text and word bounding boxes for one History capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcrDocument {
    pub width: u32,
    pub height: u32,
    pub partial: bool,
    pub failed: bool,
    pub text: String,
    pub words: Vec<OcrWord>,
}

impl OcrDocument {
    pub fn failed(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            partial: false,
            failed: true,
            text: String::new(),
            words: Vec::new(),
        }
    }

    pub fn word_text(&self, word: &OcrWord) -> &str {
        let start = word.text_off as usize;
        let end = start.saturating_add(word.text_len as usize);
        self.text.get(start..end).unwrap_or("")
    }

    /// Returns image-space `[x, y, w, h]` rectangles for every word matching any query term.
    pub fn matching_word_rects(&self, query: &SearchQuery) -> Vec<[u32; 4]> {
        if query.is_empty() {
            return Vec::new();
        }
        self.words
            .iter()
            .filter(|w| query.word_matches(self.word_text(w)))
            .map(|w| [w.x, w.y, w.w, w.h])
            .collect()
    }
}

fn fnv1a64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

fn valid_document(doc: &OcrDocument) -> bool {
    if doc.width == 0
        || doc.height == 0
        || doc.text.len() > MAX_OCR_TEXT_BYTES
        || doc.words.len() > MAX_OCR_WORDS
        || doc.text.contains('\0')
        || (doc.failed && (doc.partial || !doc.text.is_empty() || !doc.words.is_empty()))
    {
        return false;
    }
    doc.words.iter().all(|w| {
        let start = w.text_off as usize;
        let Some(end) = start.checked_add(w.text_len as usize) else {
            return false;
        };
        w.text_len > 0
            && end <= doc.text.len()
            && doc.text.is_char_boundary(start)
            && doc.text.is_char_boundary(end)
            && w.w > 0
            && w.h > 0
            && w.x < doc.width
            && w.y < doc.height
            && w.x.checked_add(w.w).is_some_and(|r| r <= doc.width)
            && w.y.checked_add(w.h).is_some_and(|b| b <= doc.height)
    })
}

/// Encodes an empty failed-OCR sidecar so unreadable or crashing captures are not retried.
pub fn encode_failed(ticks: u64, width: u32, height: u32) -> Option<Vec<u8>> {
    encode(ticks, &OcrDocument::failed(width, height))
}

/// Encodes an `OcrDocument` bound to capture `ticks` into the `.ocr` binary sidecar format.
pub fn encode(ticks: u64, doc: &OcrDocument) -> Option<Vec<u8>> {
    if !valid_document(doc) {
        return None;
    }
    let total = HEADER_BYTES
        .checked_add(doc.text.len())?
        .checked_add(doc.words.len().checked_mul(WORD_ENTRY_BYTES)?)?
        .checked_add(CHECKSUM_BYTES)?;
    if total > MAX_OCR_FILE_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(OCR_FORMAT_MAGIC);
    out.extend_from_slice(&ticks.to_le_bytes());
    out.extend_from_slice(&doc.width.to_le_bytes());
    out.extend_from_slice(&doc.height.to_le_bytes());
    let mut flags = 0u32;
    if doc.partial {
        flags |= FLAG_PARTIAL;
    }
    if doc.failed {
        flags |= FLAG_FAILED;
    }
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&(doc.text.len() as u32).to_le_bytes());
    out.extend_from_slice(&(doc.words.len() as u32).to_le_bytes());
    out.extend_from_slice(doc.text.as_bytes());
    for w in &doc.words {
        for field in [w.x, w.y, w.w, w.h, w.text_off, w.text_len] {
            out.extend_from_slice(&field.to_le_bytes());
        }
    }
    let sum = fnv1a64(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    debug_assert_eq!(out.len(), total);
    Some(out)
}

fn take_bytes<const N: usize>(buf: &mut &[u8]) -> Option<[u8; N]> {
    let head = buf.split_off(..N)?;
    head.try_into().ok()
}

struct ParsedHeader<'a> {
    partial: bool,
    failed: bool,
    text: &'a str,
    word_count: usize,
    words_tail: &'a [u8],
}

/// Fast-path decoded sidecar metadata + UTF-8 text without allocating word rectangles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    pub partial: bool,
    pub failed: bool,
}

fn parse_header(
    expected_ticks: u64,
    expected_w: u32,
    expected_h: u32,
    bytes: &[u8],
) -> Option<ParsedHeader<'_>> {
    if bytes.len() < HEADER_BYTES + CHECKSUM_BYTES || bytes.len() > MAX_OCR_FILE_BYTES {
        return None;
    }
    let (payload, sum_bytes) = bytes.split_at(bytes.len() - CHECKSUM_BYTES);
    if fnv1a64(payload).to_le_bytes() != sum_bytes {
        return None;
    }
    let mut b = payload.strip_prefix(OCR_FORMAT_MAGIC)?;
    let ticks = u64::from_le_bytes(take_bytes(&mut b)?);
    let width = u32::from_le_bytes(take_bytes(&mut b)?);
    let height = u32::from_le_bytes(take_bytes(&mut b)?);
    let flags = u32::from_le_bytes(take_bytes(&mut b)?);
    let text_len = u32::from_le_bytes(take_bytes(&mut b)?) as usize;
    let word_count = u32::from_le_bytes(take_bytes(&mut b)?) as usize;
    let partial = flags & FLAG_PARTIAL != 0;
    let failed = flags & FLAG_FAILED != 0;
    if ticks != expected_ticks
        || width != expected_w
        || height != expected_h
        || width == 0
        || height == 0
        || flags & !KNOWN_FLAGS != 0
        || (failed && (partial || text_len != 0 || word_count != 0))
        || text_len > MAX_OCR_TEXT_BYTES
        || word_count > MAX_OCR_WORDS
    {
        return None;
    }
    let expected_tail = word_count.checked_mul(WORD_ENTRY_BYTES)?;
    let text_bytes = b.split_off(..text_len)?;
    if b.len() != expected_tail {
        return None;
    }
    let text = std::str::from_utf8(text_bytes).ok()?;
    if text.contains('\0') {
        return None;
    }
    Some(ParsedHeader {
        partial,
        failed,
        text,
        word_count,
        words_tail: b,
    })
}

/// Fast path for building the search index: validates checksum, header, and UTF-8 text without
/// allocating the word rectangle table.
pub fn decode_text_only(
    expected_ticks: u64,
    expected_w: u32,
    expected_h: u32,
    bytes: &[u8],
) -> Option<DecodedText> {
    let parsed = parse_header(expected_ticks, expected_w, expected_h, bytes)?;
    Some(DecodedText {
        text: parsed.text.to_owned(),
        partial: parsed.partial,
        failed: parsed.failed,
    })
}

/// Decodes and strictly validates an `.ocr` sidecar including all word bounding boxes.
pub fn decode(
    expected_ticks: u64,
    expected_w: u32,
    expected_h: u32,
    bytes: &[u8],
) -> Option<OcrDocument> {
    let parsed = parse_header(expected_ticks, expected_w, expected_h, bytes)?;
    let mut b = parsed.words_tail;
    let mut words = Vec::with_capacity(parsed.word_count);
    for _ in 0..parsed.word_count {
        let x = u32::from_le_bytes(take_bytes(&mut b)?);
        let y = u32::from_le_bytes(take_bytes(&mut b)?);
        let w = u32::from_le_bytes(take_bytes(&mut b)?);
        let h = u32::from_le_bytes(take_bytes(&mut b)?);
        let text_off = u32::from_le_bytes(take_bytes(&mut b)?);
        let text_len = u32::from_le_bytes(take_bytes(&mut b)?);
        words.push(OcrWord {
            x,
            y,
            w,
            h,
            text_off,
            text_len,
        });
    }
    if !b.is_empty() {
        return None;
    }
    let doc = OcrDocument {
        width: expected_w,
        height: expected_h,
        partial: parsed.partial,
        failed: parsed.failed,
        text: parsed.text.to_owned(),
        words,
    };
    valid_document(&doc).then_some(doc)
}

/// Normalizes text for case-insensitive search (lowercase + collapsed whitespace).
pub fn normalize_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut need_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                need_space = true;
            }
        } else {
            if need_space {
                out.push(' ');
                need_space = false;
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Parsed search query: case-insensitive terms, every term must match as a substring.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    terms: Vec<String>,
}

impl SearchQuery {
    pub fn parse(raw: &str) -> Self {
        let mut terms: Vec<String> = Vec::new();
        for tok in raw.split_whitespace() {
            let lower: String = tok.chars().flat_map(char::to_lowercase).collect();
            if !lower.is_empty() && !terms.contains(&lower) {
                terms.push(lower);
            }
        }
        Self { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    /// Returns `true` if `normalized_text` (output of [`normalize_text`]) contains every query word
    /// as a substring.
    pub fn matches_normalized(&self, normalized_text: &str) -> bool {
        self.terms
            .iter()
            .all(|term| normalized_text.contains(term.as_str()))
    }

    /// Returns `true` if `raw_word` matches any query term (case-insensitive substring).
    pub fn word_matches(&self, raw_word: &str) -> bool {
        if self.terms.is_empty() {
            return false;
        }
        let lower: String = raw_word.chars().flat_map(char::to_lowercase).collect();
        self.terms.iter().any(|term| lower.contains(term.as_str()))
    }
}

/// Converts a BGRA8 sub-rectangle `(x0, y0, w, h)` directly into a `Gray8` destination buffer
/// using BT.601 integer luma (`(29*B + 150*G + 77*R) >> 8`).
#[allow(clippy::too_many_arguments)]
pub fn bgra_region_to_gray8(
    src_bgra: &[u8],
    src_stride: usize,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    dst: &mut [u8],
    dst_stride: usize,
) {
    let x_byte = (x0 as usize) * 4;
    let row_bytes = (w as usize) * 4;
    for row in 0..h as usize {
        let src_off = (y0 as usize + row) * src_stride + x_byte;
        let src_row = &src_bgra[src_off..src_off + row_bytes];
        let dst_off = row * dst_stride;
        let dst_row = &mut dst[dst_off..dst_off + w as usize];
        for (px, out) in src_row.as_chunks::<4>().0.iter().zip(dst_row.iter_mut()) {
            *out = ((29 * u32::from(px[0]) + 150 * u32::from(px[1]) + 77 * u32::from(px[2])) >> 8)
                as u8;
        }
    }
}

/// Converts a BGRA8 image directly into a 2x bilinear-upscaled `Gray8` buffer.
pub fn bgra_to_gray8_2x(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    if sw == 0 || sh == 0 {
        return;
    }
    let nw = sw * 2;
    let nh = sh * 2;
    // Precompute source gray8 rows so bilinear sampling reads 1 byte/pixel instead of 4.
    let mut gray = vec![0u8; sw * sh];
    bgra_region_to_gray8(src_bgra, src_stride, 0, 0, src_w, src_h, &mut gray, sw);

    for dy in 0..nh {
        let sy_f = (dy as f32 + 0.5) * 0.5 - 0.5;
        let sy0 = sy_f.floor().max(0.0) as usize;
        let sy1 = (sy0 + 1).min(sh - 1);
        let fy = (sy_f - sy0 as f32).clamp(0.0, 1.0);
        let wy1 = (fy * 256.0).round() as u32;
        let wy0 = 256 - wy1;
        let row0 = &gray[sy0 * sw..(sy0 + 1) * sw];
        let row1 = &gray[sy1 * sw..(sy1 + 1) * sw];
        let dst_row = &mut dst[dy * dst_stride..dy * dst_stride + nw];
        for (dx, out) in dst_row.iter_mut().enumerate() {
            let sx_f = (dx as f32 + 0.5) * 0.5 - 0.5;
            let sx0 = sx_f.floor().max(0.0) as usize;
            let sx1 = (sx0 + 1).min(sw - 1);
            let fx = (sx_f - sx0 as f32).clamp(0.0, 1.0);
            let wx1 = (fx * 256.0).round() as u32;
            let wx0 = 256 - wx1;
            let top = u32::from(row0[sx0]) * wx0 + u32::from(row0[sx1]) * wx1;
            let bot = u32::from(row1[sx0]) * wx0 + u32::from(row1[sx1]) * wx1;
            *out = ((top * wy0 + bot * wy1 + 32768) >> 16).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_plan_covers_small_wide_and_tall_captures_with_clean_overlaps() {
        let cfg = TileConfig::for_max_dimension(10_000);
        assert_eq!(cfg.tile_w, 2048);
        assert_eq!(cfg.tile_h, 2048);
        assert_eq!(cfg.overlap_x, 384);
        assert_eq!(cfg.overlap_y, 192);

        // Single 1080p image fits in one tile with no internal seams.
        let one = plan_tiles(1920, 1080, cfg);
        assert_eq!(one.len(), 1);
        assert_eq!(
            one[0],
            Tile {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                has_left_seam: false,
                has_right_seam: false,
                has_top_seam: false,
                has_bottom_seam: false,
            }
        );

        // Tall scrolling 3440 x 20000: 2 columns x 11 rows = 22 tiles, every tile <= 2048.
        let tall = plan_tiles(3440, 20_000, cfg);
        assert_eq!(tall.len(), 22);
        assert!(tall.iter().all(|t| t.w <= 2048 && t.h <= 2048));
        assert_eq!(tall.first().unwrap().x, 0);
        assert_eq!(tall.first().unwrap().y, 0);
        assert!(!tall.first().unwrap().has_left_seam);
        assert!(!tall.first().unwrap().has_top_seam);
        assert!(tall.first().unwrap().has_right_seam);
        assert!(tall.first().unwrap().has_bottom_seam);
        let last = tall.last().unwrap();
        assert_eq!(last.x + last.w, 3440);
        assert_eq!(last.y + last.h, 20_000);
        assert!(last.has_left_seam && last.has_top_seam);
        assert!(!last.has_right_seam && !last.has_bottom_seam);

        // Verify adjacent X and Y ranges overlap by at least overlap_x / overlap_y.
        let xs = axis_tiles(3440, 2048, 384);
        for w in xs.windows(2) {
            assert!(w[0].1 >= w[1].0 + 384);
        }
        let ys = axis_tiles(60_000, 2048, 192);
        assert_eq!(ys.first().unwrap().0, 0);
        assert_eq!(ys.last().unwrap().1, 60_000);
        for w in ys.windows(2) {
            assert!(w[0].1 >= w[1].0 + 192);
        }

        // Clamped max_dimension smaller than 2048.
        let small_max = TileConfig::for_max_dimension(512);
        assert_eq!(small_max.tile_w, 512);
        assert!(small_max.overlap_x <= 512 / 3);
        assert!(
            plan_tiles(1200, 900, small_max)
                .iter()
                .all(|t| t.w <= 512 && t.h <= 512)
        );
    }

    #[test]
    fn upscale_policy_only_targets_small_captures_within_single_tile() {
        assert!(should_upscale_2x(784, 558, 10_000));
        assert!(should_upscale_2x(620, 548, 10_000));
        assert!(should_upscale_2x(1024, 1024, 10_000));
        assert!(!should_upscale_2x(1920, 1080, 10_000));
        assert!(!should_upscale_2x(3440, 20_000, 10_000));
        assert!(!should_upscale_2x(8, 8, 10_000));
        assert!(!should_upscale_2x(800, 600, 1024));
    }

    #[test]
    fn tile_join_drops_seam_clips_deduplicates_overlaps_and_orders_reading_lines() {
        let cfg = TileConfig {
            tile_w: 1000,
            tile_h: 1000,
            overlap_x: 200,
            overlap_y: 100,
        };
        let tiles = plan_tiles(1600, 1000, cfg);
        assert_eq!(tiles.len(), 2);
        let t0 = tiles[0]; // [0..1000)
        let t1 = tiles[1]; // [600..1600)

        let mut merger = TileMerger::new();
        // Tile 0: "Hello" on left, "SeamWord" cleanly inside overlap at x=750, "Clip" clipped at right seam x=997.
        merger.add_tile_words(
            t0,
            [
                RawTileWord {
                    text: "Hello".into(),
                    x: 40.0,
                    y: 50.0,
                    w: 80.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "SeamWr".into(),
                    x: 750.0,
                    y: 50.0,
                    w: 120.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "Cli".into(),
                    x: 980.0,
                    y: 50.0,
                    w: 18.0, // right edge at 998 -> 2 px from internal seam (< 4 px) -> dropped!
                    h: 24.0,
                },
            ],
        );
        // Tile 1 (starts at x=600): "SeamWord" intact at local x=150 (margin=150 vs t0 margin=130 -> wins!),
        // "Clipped" intact at local x=380 (image x=980), "World" at local x=600.
        merger.add_tile_words(
            t1,
            [
                RawTileWord {
                    text: "SeamWord".into(),
                    x: 150.0,
                    y: 51.0,
                    w: 120.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "Clipped".into(),
                    x: 380.0,
                    y: 50.0,
                    w: 90.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "World".into(),
                    x: 600.0,
                    y: 50.0,
                    w: 80.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "SecondLine".into(),
                    x: 100.0,
                    y: 120.0,
                    w: 140.0,
                    h: 24.0,
                },
            ],
        );

        assert_eq!(merger.dropped_edge_clips, 1);
        assert_eq!(merger.deduped_overlaps, 1);

        let doc = merger.finish(1600, 1000, false);
        assert!(!doc.partial);
        assert_eq!(doc.text, "Hello SeamWord Clipped World\nSecondLine");
        assert_eq!(doc.words.len(), 5);
        assert_eq!(doc.word_text(&doc.words[0]), "Hello");
        assert_eq!(doc.word_text(&doc.words[1]), "SeamWord");
        assert_eq!(doc.word_text(&doc.words[2]), "Clipped");
        assert_eq!(doc.word_text(&doc.words[3]), "World");
        assert_eq!(doc.word_text(&doc.words[4]), "SecondLine");
        assert_eq!((doc.words[2].x, doc.words[2].y), (980, 50));
    }

    #[test]
    fn binary_format_round_trips_and_rejects_damage_wrong_key_and_oversize() {
        let mut merger = TileMerger::new();
        let tile = plan_tiles(1280, 720, TileConfig::default())[0];
        merger.add_tile_words(
            tile,
            [
                RawTileWord {
                    text: "Invoice".into(),
                    x: 20.0,
                    y: 30.0,
                    w: 110.0,
                    h: 28.0,
                },
                RawTileWord {
                    text: "Überprüfung".into(),
                    x: 145.0,
                    y: 30.0,
                    w: 150.0,
                    h: 28.0,
                },
            ],
        );
        let doc = merger.finish(1280, 720, true);
        let ticks = 134_116_992_000_000_000u64;
        let mut bytes = encode(ticks, &doc).unwrap();

        assert_eq!(decode(ticks, 1280, 720, &bytes).unwrap(), doc);
        assert_eq!(
            decode_text_only(ticks, 1280, 720, &bytes).unwrap(),
            DecodedText {
                text: doc.text.clone(),
                partial: true,
                failed: false,
            }
        );

        // Wrong ticks or dimensions must fail.
        assert!(decode(ticks + 1, 1280, 720, &bytes).is_none());
        assert!(decode(ticks, 1281, 720, &bytes).is_none());
        assert!(decode(ticks, 1280, 721, &bytes).is_none());

        // Every truncation and single-bit flip must fail.
        for i in 0..bytes.len() {
            assert!(decode(ticks, 1280, 720, &bytes[..i]).is_none());
            bytes[i] ^= 1;
            assert!(decode(ticks, 1280, 720, &bytes).is_none());
            assert!(decode_text_only(ticks, 1280, 720, &bytes).is_none());
            bytes[i] ^= 1;
        }

        // Trailing extra byte must fail.
        let mut extended = bytes.clone();
        extended.push(0);
        assert!(decode(ticks, 1280, 720, &extended).is_none());

        // Unknown version with recomputed checksum must fail.
        let mut bad_ver = bytes.clone();
        bad_ver[3] = 2;
        let len = bad_ver.len();
        let sum = fnv1a64(&bad_ver[..len - 8]).to_le_bytes();
        bad_ver[len - 8..].copy_from_slice(&sum);
        assert!(decode(ticks, 1280, 720, &bad_ver).is_none());

        // Unknown flags bit with recomputed checksum must fail.
        let mut bad_flags = bytes.clone();
        bad_flags[20..24].copy_from_slice(&0x80u32.to_le_bytes());
        let sum = fnv1a64(&bad_flags[..len - 8]).to_le_bytes();
        bad_flags[len - 8..].copy_from_slice(&sum);
        assert!(decode(ticks, 1280, 720, &bad_flags).is_none());

        // Oversized buffer must fail immediately.
        let huge = vec![0u8; MAX_OCR_FILE_BYTES + 1];
        assert!(decode(ticks, 1280, 720, &huge).is_none());
        assert!(decode_text_only(ticks, 1280, 720, &huge).is_none());

        // Empty document (0 words) round-trips cleanly.
        let empty = OcrDocument {
            width: 640,
            height: 480,
            partial: false,
            failed: false,
            text: String::new(),
            words: Vec::new(),
        };
        let eb = encode(ticks, &empty).unwrap();
        assert_eq!(decode(ticks, 640, 480, &eb).unwrap(), empty);

        // Failed sidecar round-trips cleanly with FLAG_FAILED.
        let fb = encode_failed(ticks, 640, 480).unwrap();
        let fdoc = decode(ticks, 640, 480, &fb).unwrap();
        assert!(fdoc.failed && !fdoc.partial && fdoc.text.is_empty() && fdoc.words.is_empty());
        assert_eq!(
            decode_text_only(ticks, 640, 480, &fb).unwrap(),
            DecodedText {
                text: String::new(),
                partial: false,
                failed: true,
            }
        );
    }

    #[test]
    fn wide_words_crossing_seam_at_3840px_are_not_lost() {
        let cfg = TileConfig::default();
        let tiles = plan_tiles(3840, 1080, cfg);
        assert_eq!(tiles.len(), 3);
        let t0 = tiles[0]; // [0..2048)
        let t1 = tiles[1]; // [1664..3712), overlap with t0 is [1664..2048) = 384 px
        let seam_mid = (t1.x as f32 + (t0.x + t0.w) as f32) * 0.5;

        for width_px in [400.0f32, 500.0, 700.0] {
            // Center the wide word across the 384 px overlap zone [1664..2048) so BOTH tiles clip it.
            let word_x0 = seam_mid - width_px * 0.5;
            let word_x1 = word_x0 + width_px;
            assert!(word_x0 < t1.x as f32 && word_x1 > (t0.x + t0.w) as f32);

            let mut merger = TileMerger::new();
            merger.add_tile_words(
                t0,
                [RawTileWord {
                    text: "WideTokenLeftPart".into(),
                    x: word_x0,
                    y: 80.0,
                    w: t0.w as f32 - word_x0,
                    h: 28.0,
                }],
            );
            merger.add_tile_words(
                t1,
                [RawTileWord {
                    text: "WideTokenRightPart".into(),
                    x: 0.0,
                    y: 80.0,
                    w: word_x1 - t1.x as f32,
                    h: 28.0,
                }],
            );

            let doc = merger.finish(3840, 1080, false);
            assert!(
                !doc.words.is_empty(),
                "wide word ({width_px} px) crossing 3840 px seam must not be lost in both tiles"
            );
            assert!(
                doc.text.contains("WideToken"),
                "expected WideToken preserved for {width_px} px word, got {:?}",
                doc.text
            );
        }
    }

    #[test]
    fn split_vs_whole_word_across_seam_never_duplicates() {
        let cfg = TileConfig::default();
        let tiles = plan_tiles(3840, 1080, cfg);
        let t0 = tiles[0]; // [0..2048)
        let t1 = tiles[1]; // [1664..3712)

        // Case 1: Tile 0 has 2 split pieces in overlap; Tile 1 has 1 whole word.
        let mut m1 = TileMerger::new();
        m1.add_tile_words(
            t0,
            [
                RawTileWord {
                    text: "Super".into(),
                    x: 1850.0,
                    y: 100.0,
                    w: 60.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "Sonic".into(),
                    x: 1912.0,
                    y: 100.0,
                    w: 60.0,
                    h: 24.0,
                },
            ],
        );
        m1.add_tile_words(
            t1,
            [RawTileWord {
                text: "SuperSonic".into(),
                x: 1850.0 - t1.x as f32,
                y: 100.0,
                w: 122.0,
                h: 24.0,
            }],
        );
        let d1 = m1.finish(3840, 1080, false);
        assert_eq!(
            d1.words.len(),
            1,
            "split-then-whole must keep 1 word: {:?}",
            d1.text
        );
        assert_eq!(d1.text, "SuperSonic");

        // Case 2: Tile 0 has 1 whole word; Tile 1 has 2 split pieces (even with larger margin!).
        let mut m2 = TileMerger::new();
        m2.add_tile_words(
            t0,
            [RawTileWord {
                text: "SuperSonic".into(),
                x: 1810.0,
                y: 100.0,
                w: 122.0,
                h: 24.0,
            }],
        );
        m2.add_tile_words(
            t1,
            [
                RawTileWord {
                    text: "Super".into(),
                    x: 1810.0 - t1.x as f32,
                    y: 100.0,
                    w: 60.0,
                    h: 24.0,
                },
                RawTileWord {
                    text: "Sonic".into(),
                    x: 1872.0 - t1.x as f32,
                    y: 100.0,
                    w: 60.0,
                    h: 24.0,
                },
            ],
        );
        let d2 = m2.finish(3840, 1080, false);
        assert_eq!(
            d2.words.len(),
            1,
            "whole-then-split must keep 1 word: {:?}",
            d2.text
        );
        assert_eq!(d2.text, "SuperSonic");
    }

    #[test]
    fn hostile_sidecar_with_valid_checksum_is_rejected() {
        let ticks = 134_116_992_000_000_000u64;
        let craft =
            |w: u32, h: u32, flags: u32, text: &[u8], word_count: u32, words: &[[u32; 6]]| {
                let mut buf = Vec::new();
                buf.extend_from_slice(OCR_FORMAT_MAGIC);
                buf.extend_from_slice(&ticks.to_le_bytes());
                buf.extend_from_slice(&w.to_le_bytes());
                buf.extend_from_slice(&h.to_le_bytes());
                buf.extend_from_slice(&flags.to_le_bytes());
                buf.extend_from_slice(&(text.len() as u32).to_le_bytes());
                buf.extend_from_slice(&word_count.to_le_bytes());
                buf.extend_from_slice(text);
                for entry in words {
                    for f in entry {
                        buf.extend_from_slice(&f.to_le_bytes());
                    }
                }
                let sum = fnv1a64(&buf);
                buf.extend_from_slice(&sum.to_le_bytes());
                buf
            };

        // 1. Word count exceeds MAX_OCR_WORDS (even with valid checksum).
        let bad_count = craft(100, 100, 0, b"hi", (MAX_OCR_WORDS + 1) as u32, &[]);
        assert!(decode(ticks, 100, 100, &bad_count).is_none());

        // 2. Word count mismatch vs tail bytes.
        let bad_tail = craft(100, 100, 0, b"hi", 2, &[[0, 0, 10, 10, 0, 2]]);
        assert!(decode(ticks, 100, 100, &bad_tail).is_none());

        // 3. u32 overflow in x + w.
        let overflow_x = craft(100, 100, 0, b"hi", 1, &[[50, 0, u32::MAX, 10, 0, 2]]);
        assert!(decode(ticks, 100, 100, &overflow_x).is_none());

        // 4. u32 overflow in y + h.
        let overflow_y = craft(100, 100, 0, b"hi", 1, &[[0, 50, 10, u32::MAX, 0, 2]]);
        assert!(decode(ticks, 100, 100, &overflow_y).is_none());

        // 5. Out-of-bounds rectangle (x + w > width).
        let oob_rect = craft(100, 100, 0, b"hi", 1, &[[90, 0, 20, 10, 0, 2]]);
        assert!(decode(ticks, 100, 100, &oob_rect).is_none());

        // 6. Zero-width or zero-height rectangle.
        let zero_rect = craft(100, 100, 0, b"hi", 1, &[[0, 0, 0, 10, 0, 2]]);
        assert!(decode(ticks, 100, 100, &zero_rect).is_none());

        // 7. text_off + text_len overflow / out of bounds.
        let bad_off = craft(100, 100, 0, b"hi", 1, &[[0, 0, 10, 10, u32::MAX, 2]]);
        assert!(decode(ticks, 100, 100, &bad_off).is_none());
        let oob_off = craft(100, 100, 0, b"hi", 1, &[[0, 0, 10, 10, 1, 5]]);
        assert!(decode(ticks, 100, 100, &oob_off).is_none());

        // 8. Non-UTF8 char boundary inside multi-byte char ("é" is 2 bytes).
        let bad_boundary = craft(100, 100, 0, "é".as_bytes(), 1, &[[0, 0, 10, 10, 1, 1]]);
        assert!(decode(ticks, 100, 100, &bad_boundary).is_none());

        // 9. Zero-length word text_len.
        let zero_len = craft(100, 100, 0, b"hi", 1, &[[0, 0, 10, 10, 0, 0]]);
        assert!(decode(ticks, 100, 100, &zero_len).is_none());

        // 10. FLAG_FAILED combined with FLAG_PARTIAL or non-empty text.
        let bad_fail_1 = craft(100, 100, FLAG_FAILED | FLAG_PARTIAL, b"", 0, &[]);
        assert!(decode(ticks, 100, 100, &bad_fail_1).is_none());
        let bad_fail_2 = craft(100, 100, FLAG_FAILED, b"hi", 0, &[]);
        assert!(decode(ticks, 100, 100, &bad_fail_2).is_none());
    }

    #[test]
    fn normalization_and_matching_are_case_insensitive_all_words_substring() {
        let norm = normalize_text("  Workspace   OVERVIEW:\nTotal Views 84,372 · Überprüfung  ");
        assert_eq!(norm, "workspace overview: total views 84,372 · überprüfung");

        let q_empty = SearchQuery::parse("   ");
        assert!(q_empty.is_empty());
        assert!(q_empty.matches_normalized(&norm));

        // All words required, order independent, case-insensitive, substring matches.
        assert!(SearchQuery::parse("OVER view").matches_normalized(&norm));
        assert!(SearchQuery::parse("84,372 work").matches_normalized(&norm));
        assert!(SearchQuery::parse("ÜBER").matches_normalized(&norm));
        assert!(!SearchQuery::parse("overview missing").matches_normalized(&norm));

        // Word-level matching for picture highlights.
        let q = SearchQuery::parse("work 84,372");
        assert!(q.word_matches("Workspace"));
        assert!(q.word_matches("84,372"));
        assert!(!q.word_matches("overview"));
    }

    #[test]
    fn gray8_and_2x_upscale_preserve_luma_bounds() {
        let bgra = [
            0u8, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0, 255, 0, 255,
        ];
        let mut g = [0u8; 4];
        bgra_region_to_gray8(&bgra, 8, 0, 0, 2, 2, &mut g, 2);
        // Red ~ 76, White = 255, Black = 0, Green ~ 149.
        assert_eq!(g[0], 76);
        assert_eq!(g[1], 255);
        assert_eq!(g[2], 0);
        assert_eq!(g[3], 149);

        let mut g2 = [0u8; 16];
        bgra_to_gray8_2x(&bgra, 2, 2, 8, &mut g2, 4);
        assert_eq!(g2[0], 76);
        assert_eq!(g2[3], 255);
        assert_eq!(g2[12], 0);
        assert_eq!(g2[15], 149);
    }
}
