//! Exact pixelation column mappings, retained only for one effect render.
use cookie_cutter_core::{GlobalLogical, Rect};

const MAXIMUM_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Column {
    pub block: i64,
    pub samples: (u32, u32),
}

pub(super) fn columns(
    size: [u32; 2],
    bounds: Rect<GlobalLogical>,
    document: Rect<GlobalLogical>,
    source_width: u32,
    scale: f64,
    block: f64,
    phase: f64,
) -> Option<Vec<Column>> {
    if size.contains(&0)
        || source_width == 0
        || !scale.is_finite()
        || scale <= 0.
        || !block.is_finite()
        || block <= 0.
    {
        return None;
    }
    let bytes = (size[0] as usize).checked_mul(size_of::<Column>())?;
    let pixel_bytes = usize::try_from(u64::from(size[0]) * u64::from(size[1]))
        .ok()?
        .checked_mul(size_of::<egui::Color32>())?;
    // Replace the optional color cache, within the existing conservative
    // scratch reservation. Very wide or shallow tiles keep the old path.
    if bytes > MAXIMUM_BYTES.min(pixel_bytes) {
        return None;
    }
    let mut columns: Vec<Column> = Vec::new();
    columns.try_reserve_exact(size[0] as usize).ok()?;
    let ratio = f64::from(source_width) / document.width();
    for x in 0..size[0] {
        // Pixelation has no halo. Keep the renderer's operation order rather
        // than deriving boundaries or advancing an accumulated coordinate.
        let gx = bounds.min.x + (f64::from(x) - 0. + 0.5) / scale;
        let bx = ((gx - document.min.x - phase) / block).floor() as i64;
        let column = if let Some(last) = columns.last().filter(|last| last.block == bx) {
            *last
        } else {
            Column {
                block: bx,
                samples: span(
                    document.min.x + phase + bx as f64 * block,
                    block,
                    document.min.x,
                    ratio,
                    source_width,
                ),
            }
        };
        columns.push(column);
    }
    Some(columns)
}

pub(super) fn span(position: f64, size: f64, origin: f64, ratio: f64, length: u32) -> (u32, u32) {
    #[cfg(test)]
    super::performance::record_sample_bounds(1);
    let start = ((position - origin) * ratio)
        .floor()
        .clamp(0., f64::from(length - 1)) as u32;
    let end = ((position + size - origin) * ratio)
        .ceil()
        .clamp(f64::from(start + 1), f64::from(length)) as u32;
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_is_bounded_and_uncacheable_tiles_fall_back() {
        let document = Rect::from_xywh(-10., -20., 3840., 2160.).unwrap();
        for size in [[3840, 2160], [4096, 4], [1, 4]] {
            let columns = columns(size, document, document, 3840, 1., 3., 0.).unwrap();
            let bytes = columns.capacity() * size_of::<Column>();
            assert!(bytes <= MAXIMUM_BYTES);
            assert!(bytes as u64 <= u64::from(size[0]) * u64::from(size[1]) * 4);
        }
        for size in [[0, 4], [1, 0], [3840, 3], [4097, 4], [u32::MAX, 2]] {
            assert!(columns(size, document, document, 3840, 1., 3., 0.).is_none());
        }
        for (scale, block) in [(0., 3.), (f64::INFINITY, 3.), (1., 0.), (1., f64::NAN)] {
            assert!(columns([8, 8], document, document, 3840, scale, block, 0.).is_none());
        }
    }

    #[test]
    fn clipped_and_fractional_spans_keep_floor_ceil_and_minimum_sample() {
        assert_eq!(span(-1.25, 1.5, 0., 1., 10), (0, 1));
        assert_eq!(span(9.5, 3., 0., 1., 10), (9, 10));
        assert_eq!(span(0.25, 1., 0., 2., 20), (0, 3));
        assert_eq!(span(-12.75, 1., -13., 2., 20), (0, 3));
    }
}
