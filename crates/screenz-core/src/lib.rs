pub mod image;
pub mod pixel;
pub mod rect;
pub mod stats;

pub use image::{Bgra8Image, ImageDiff, ImageError};
pub use pixel::{SimdLevel, bgra_to_rgb, bgra_to_rgb_with, bgra_to_rgba, bgra_to_rgba_with};
pub use rect::Rect;
pub use stats::{Stats, summarize};
