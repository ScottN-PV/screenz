pub mod agent_text;
pub mod history_edits;
pub mod image;
pub mod mcp_config;
pub mod ocr;
pub mod pixel;
pub mod policy;
pub mod rect;
pub mod report_url;
pub mod secrets;
pub mod stats;

pub use image::{Bgra8Image, ImageDiff, ImageError};
pub use mcp_config::{MAX_MCP_CONFIG_BYTES, parse_mcp_enabled};
pub use pixel::{SimdLevel, bgra_to_rgb, bgra_to_rgb_with, bgra_to_rgba, bgra_to_rgba_with};
pub use rect::Rect;
pub use secrets::{
    Confidence, Finding, Masked, Options as SecretOptions, ParseSecretKindError, SecretKind,
    WordSpan, WordsForFindings, find_and_mask, find_secrets, mask_secrets, words_for_finding,
    words_for_findings,
};
pub use stats::{Stats, summarize};
