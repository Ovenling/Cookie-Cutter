//! Deterministic CPU reference rendering for `Cookie Cutter`.
//!
//! The reference path is authoritative for export semantics and security
//! tests. A GPU presenter may optimize interactive previews, but must preserve
//! this crate's clipping, layer order, and strong-effect behavior.

mod annotations;
mod effects;
mod image;
mod pipeline;
mod png;
pub mod preview;
mod reference;
mod smooth;
pub use smooth::BlurKernel;
mod spotlight;
mod text;

pub use effects::{preview_blur, preview_box_blur};
pub use image::{Image, ImageError};
pub use pipeline::render_screenshot_base_cancellable;
pub use png::{PngError, encode_png, encode_png_cancellable, encode_png_into};
pub use reference::{CapturedOutput, ReferenceRenderer, RenderError};
pub use spotlight::{SpotlightMask, blur_highlight_image_cancellable};
#[cfg(windows)]
pub use text::installed_font_families;
pub use text::{
    TextCaretAffinity, TextCaretGeometry, TextCaretPosition, TextMeasurement, hit_test_text,
    hit_test_text_cancellable, measure_text, measure_text_cancellable, text_caret_geometry,
    text_caret_geometry_cancellable,
};

#[cfg(test)]
mod tests;
