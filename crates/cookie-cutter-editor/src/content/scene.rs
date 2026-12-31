//! The preview revision belongs to one canvas and never survives direct exports.
use super::*;

#[derive(PartialEq)]
pub(super) struct Key {
    revision: u64,
    source: (usize, u32, u32, bool),
    document: Rect<GlobalLogical>,
    scale: f64,
}

impl Key {
    pub(super) fn new(
        revision: u64,
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
    ) -> Self {
        Self {
            revision,
            source: (
                source.pixels.as_ref().as_ptr() as usize,
                source.width,
                source.height,
                source.known_opaque,
            ),
            document,
            scale,
        }
    }
}
