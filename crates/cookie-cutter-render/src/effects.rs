#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use std::sync::atomic::AtomicBool;

use cookie_cutter_core::{
    CapturePixels, EditorDocument, ExportPlan, GlobalLogical, IntRect, Local, Rect, SceneObject,
    scene::SceneObjectPayload,
};

use crate::pipeline::{PixelBounds, Raster};
use crate::pipeline::{export_pixel_center, floor_i64, pixel_bounds, unclamped_pixel_bounds};
use crate::reference::RenderCancellation;
use crate::{Image, RenderError};

/// Produces the bounded box blur used by strong redaction.
///
/// # Errors
///
/// Returns a typed image, footprint, or cancellation error before publishing
/// a partial preview.
pub fn preview_box_blur(
    source: &Image,
    radius: u32,
    bounds: IntRect<CapturePixels>,
    cancel: &AtomicBool,
) -> Result<Image, RenderError> {
    preview_filter(source, radius, bounds, cancel, box_blur_region)
}

/// Preview ordinary blur with the same weights and clipping as export.
///
/// # Errors
/// Returns invalid footprint, allocation or cancellation errors.
pub fn preview_blur(
    source: &Image,
    radius: u32,
    bounds: IntRect<CapturePixels>,
    cancel: &AtomicBool,
) -> Result<Image, RenderError> {
    preview_filter(source, radius, bounds, cancel, crate::smooth::region)
}
type Filter = fn(&Image, u32, PixelBounds, &RenderCancellation<'_>) -> Result<Image, RenderError>;
fn preview_filter(
    source: &Image,
    radius: u32,
    bounds: IntRect<CapturePixels>,
    cancel: &AtomicBool,
    filter: Filter,
) -> Result<Image, RenderError> {
    let min_x = u32::try_from(bounds.min_x).map_err(|_| RenderError::EffectFootprint)?;
    let min_y = u32::try_from(bounds.min_y).map_err(|_| RenderError::EffectFootprint)?;
    let max_x = u32::try_from(bounds.max_x).map_err(|_| RenderError::EffectFootprint)?;
    let max_y = u32::try_from(bounds.max_y).map_err(|_| RenderError::EffectFootprint)?;
    if max_x > source.width() || max_y > source.height() || min_x >= max_x || min_y >= max_y {
        return Err(RenderError::EffectFootprint);
    }
    filter(
        source,
        radius,
        PixelBounds {
            min_x,
            min_y,
            max_x,
            max_y,
        },
        &RenderCancellation::new(cancel),
    )
}

pub(crate) fn apply_ordinary_effects(
    plan: &ExportPlan,
    document: &EditorDocument,
    effect_source: &Image,
    target: &mut Raster<'_>,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    // Each ordinary effect samples the same captured desktop atlas. Effects
    // therefore never recursively accumulate; later objects only win where
    // their own mask overlaps an earlier object.
    for object in document
        .scene_objects
        .iter()
        .filter(|object| object.visible)
    {
        cancel.checkpoint()?;
        match &object.payload {
            SceneObjectPayload::Blur { radius } => {
                let radius = effect_radius_pixels(plan, *radius)?;
                apply_blur(plan, object, effect_source, target, radius, cancel)?;
            }
            SceneObjectPayload::Pixelate {
                block_size,
                phase_x,
                phase_y,
            } => apply_pixelate(
                plan,
                object,
                effect_source,
                target,
                (*block_size, *phase_x, *phase_y),
                cancel,
            )?,
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn apply_strong_effects(
    plan: &ExportPlan,
    document: &EditorDocument,
    source: &Image,
    target: &mut Raster<'_>,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    // The strong tools deliberately use the same captured source and exact
    // algorithms as the ordinary tools. Their larger parameters make the
    // flattened result substantially more destructive, but unlike the former
    // synthetic implementation they intentionally retain coarse source cues.
    for object in document
        .scene_objects
        .iter()
        .filter(|object| object.visible)
    {
        cancel.checkpoint()?;
        match &object.payload {
            SceneObjectPayload::StrongBlur { radius, .. } => {
                let radius = effect_radius_pixels(plan, *radius)?;
                apply_blur(plan, object, source, target, radius, cancel)?;
            }
            SceneObjectPayload::StrongPixelate { block_size, .. } => apply_pixelate(
                plan,
                object,
                source,
                target,
                (*block_size, 0.0, 0.0),
                cancel,
            )?,
            _ => {}
        }
    }
    Ok(())
}

fn apply_blur(
    plan: &ExportPlan,
    object: &SceneObject,
    source: &Image,
    target: &mut Raster<'_>,
    radius: u32,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let inverse = object.transform.inverse().map_err(RenderError::Core)?;
    let Some(bounds) =
        pixel_bounds(plan, object.global_bounds(), 1.0).and_then(|b| b.intersection(target.bounds))
    else {
        return Ok(());
    };
    let filter: Filter = if matches!(object.payload, SceneObjectPayload::StrongBlur { .. }) {
        box_blur_region
    } else {
        crate::smooth::region
    };
    let filtered = filter(source, radius, bounds, cancel)?;
    for y in bounds.min_y..bounds.max_y {
        cancel.checkpoint()?;
        for x in bounds.min_x..bounds.max_x {
            if plan.mask.value(x, y) == Some(0) {
                continue;
            }
            let local = inverse.transform_point(export_pixel_center(plan, x, y));
            if object.local_bounds.contains(local)
                && let Some(pixel) = filtered.pixel(x - bounds.min_x, y - bounds.min_y)
            {
                target.set_pixel(x, y, pixel);
            }
        }
    }
    Ok(())
}

fn apply_pixelate(
    plan: &ExportPlan,
    object: &SceneObject,
    source: &Image,
    target: &mut Raster<'_>,
    parameters: (f64, f64, f64),
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let (block_size, phase_x, phase_y) = parameters;
    let inverse = object.transform.inverse().map_err(RenderError::Core)?;
    let phase = object
        .transform
        .transform_point(cookie_cutter_core::Point::<Local>::new(phase_x, phase_y));
    let Some(bounds) =
        pixel_bounds(plan, object.global_bounds(), 1.0).and_then(|b| b.intersection(target.bounds))
    else {
        return Ok(());
    };
    let mut blocks = BlockColorCache::default();
    for y in bounds.min_y..bounds.max_y {
        cancel.checkpoint()?;
        for x in bounds.min_x..bounds.max_x {
            if plan.mask.value(x, y) == Some(0) {
                continue;
            }
            let global = export_pixel_center(plan, x, y);
            let local = inverse.transform_point(global);
            if !object.local_bounds.contains(local) {
                continue;
            }
            let key = (
                floor_i64((global.x - phase.x) / block_size),
                floor_i64((global.y - phase.y) / block_size),
            );
            let color = if let Some(color) = blocks.get(key) {
                color
            } else {
                let global_rect = Rect::<GlobalLogical>::from_xywh(
                    (key.0 as f64).mul_add(block_size, phase.x),
                    (key.1 as f64).mul_add(block_size, phase.y),
                    block_size,
                    block_size,
                )
                .map_err(RenderError::Core)?;
                let color = average_global_rect(plan, source, global_rect, cancel)?;
                blocks.insert(key, color);
                color
            };
            target.set_pixel(x, y, color);
        }
    }
    Ok(())
}

const PIXELATE_CACHE_ENTRIES: usize = 128;
type BlockColorEntry = Option<((i64, i64), [u8; 4])>;

/// Fixed-capacity cache for pixel blocks. A dense cache is deliberately used
/// instead of an input-proportional map: misses only repeat deterministic
/// sampling work and can never turn a legal image into an unbounded allocation.
#[derive(Debug)]
struct BlockColorCache {
    entries: [BlockColorEntry; PIXELATE_CACHE_ENTRIES],
}

impl Default for BlockColorCache {
    fn default() -> Self {
        Self {
            entries: [None; PIXELATE_CACHE_ENTRIES],
        }
    }
}

impl BlockColorCache {
    fn get(&self, key: (i64, i64)) -> Option<[u8; 4]> {
        self.entries[Self::slot(key)]
            .filter(|(candidate, _)| *candidate == key)
            .map(|(_, color)| color)
    }

    fn insert(&mut self, key: (i64, i64), color: [u8; 4]) {
        self.entries[Self::slot(key)] = Some((key, color));
    }

    fn slot(key: (i64, i64)) -> usize {
        // Direct mapping keeps lookup cost independent of the fixed capacity.
        // Keys from one block row occupy distinct slots until the cache's
        // advertised 128-entry capacity is exhausted; collisions only repeat
        // deterministic averaging work and cannot alter the result.
        let mixed = (key.0 as u64).wrapping_add((key.1 as u64).wrapping_mul(0x9e37_79b9));
        usize::try_from(mixed % PIXELATE_CACHE_ENTRIES as u64).unwrap_or(0)
    }
}

pub(crate) fn effect_radius_pixels(plan: &ExportPlan, radius: f64) -> Result<u32, RenderError> {
    let pixels = radius * plan.export_scale();
    if !pixels.is_finite() || pixels > f64::from(u32::MAX / 2) {
        return Err(RenderError::EffectFootprint);
    }
    Ok(pixels.ceil().max(1.0) as u32)
}

/// Deterministic separable box blur in premultiplied space. Only work that can
/// influence `target_bounds` is retained, while the fixed kernel denominator
/// continues to treat samples outside the atlas and capture union as zero.
pub(crate) fn box_blur_region(
    source: &Image,
    radius: u32,
    target_bounds: PixelBounds,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    let width = source.width();
    let height = source.height();
    let kernel = u64::from(radius).saturating_mul(2).saturating_add(1);
    let normalizer = BlurNormalizer::new(kernel);
    let target_width = target_bounds.max_x - target_bounds.min_x;
    let target_height = target_bounds.max_y - target_bounds.min_y;
    let source_min_x = target_bounds.min_x.saturating_sub(radius);
    let source_max_x = target_bounds.max_x.saturating_add(radius).min(width);
    let source_min_y = target_bounds.min_y.saturating_sub(radius);
    let source_max_y = target_bounds.max_y.saturating_add(radius).min(height);
    let source_height = source_max_y - source_min_y;
    let mut horizontal = Image::transparent(target_width, source_height)?;
    let row_bytes = target_width as usize * 4;
    let source_row_bytes = width as usize * 4;
    let source_rows = &source.as_rgba()
        [source_min_y as usize * source_row_bytes..source_max_y as usize * source_row_bytes];
    let first_count = (target_bounds
        .min_x
        .saturating_add(radius)
        .saturating_add(1)
        .min(width)
        - source_min_x) as usize;
    let left_padding = radius.saturating_sub(target_bounds.min_x);
    for (row, output) in source_rows
        .chunks_exact(source_row_bytes)
        .zip(horizontal.as_rgba_mut().chunks_exact_mut(row_bytes))
    {
        cancel.checkpoint()?;
        let samples = &row[source_min_x as usize * 4..source_max_x as usize * 4];
        if source.known_opaque() {
            rolling_blur_row::<true>(samples, output, first_count, left_padding, normalizer);
        } else {
            rolling_blur_row::<false>(samples, output, first_count, left_padding, normalizer);
        }
    }

    let mut result = Image::transparent(target_width, target_height)?;
    // Traverse rows contiguously. The former column prefixes walked a full
    // screenshot with a cache-hostile stride for every x coordinate.
    let mut sums = vec![[0_u64; 4]; target_width as usize];
    let first_bottom = target_bounds
        .min_y
        .saturating_add(radius)
        .saturating_add(1)
        .min(height)
        - source_min_y;
    for row in horizontal.as_rgba()[..first_bottom as usize * row_bytes].chunks_exact(row_bytes) {
        cancel.checkpoint()?;
        for (sum, pixel) in sums.iter_mut().zip(row.chunks_exact(4)) {
            for channel in 0..4 {
                sum[channel] += u64::from(pixel[channel]);
            }
        }
    }
    for (local_y, output) in result.as_rgba_mut().chunks_exact_mut(row_bytes).enumerate() {
        cancel.checkpoint()?;
        let y = target_bounds.min_y + local_y as u32;
        if local_y > 0 {
            let bottom = y.saturating_add(radius);
            if bottom < height {
                let start = (bottom - source_min_y) as usize * row_bytes;
                for (sum, pixel) in sums
                    .iter_mut()
                    .zip(horizontal.as_rgba()[start..start + row_bytes].chunks_exact(4))
                {
                    for channel in 0..4 {
                        sum[channel] += u64::from(pixel[channel]);
                    }
                }
            }
            if let Some(top) = y.checked_sub(radius).and_then(|y| y.checked_sub(1)) {
                let start = (top - source_min_y) as usize * row_bytes;
                for (sum, pixel) in sums
                    .iter_mut()
                    .zip(horizontal.as_rgba()[start..start + row_bytes].chunks_exact(4))
                {
                    for channel in 0..4 {
                        sum[channel] -= u64::from(pixel[channel]);
                    }
                }
            }
        }
        for (sum, pixel) in sums.iter().zip(output.chunks_exact_mut(4)) {
            let alpha = normalizer.normalize(sum[3]);
            if alpha == 0 {
                pixel.fill(0);
            } else {
                for channel in 0..3 {
                    pixel[channel] = unpremultiply(normalizer.normalize(sum[channel]), alpha);
                }
                pixel[3] = alpha;
            }
        }
    }
    Ok(result)
}

// `source` is the clipped footprint for this nonempty output row. `first_count`
// samples enter its initial window, and `left_padding` further outputs precede
// the first sample leaving it. OPAQUE comes only from immutable image metadata.
fn rolling_blur_row<const OPAQUE: bool>(
    source: &[u8],
    output: &mut [u8],
    first_count: usize,
    left_padding: u32,
    normalizer: BlurNormalizer,
) {
    let premultiply = |pixel: &[u8]| {
        let alpha = if OPAQUE { 255 } else { u64::from(pixel[3]) };
        if OPAQUE || alpha == 255 {
            [
                u64::from(pixel[0]),
                u64::from(pixel[1]),
                u64::from(pixel[2]),
                alpha,
            ]
        } else {
            [
                (u64::from(pixel[0]) * alpha + 127) / 255,
                (u64::from(pixel[1]) * alpha + 127) / 255,
                (u64::from(pixel[2]) * alpha + 127) / 255,
                alpha,
            ]
        }
    };
    let write_sum = |pixel: &mut [u8], sums: [u64; 4]| {
        for channel in 0..4 {
            pixel[channel] = normalizer.normalize(sums[channel]);
        }
    };
    let mut sums = [0_u64; 4];
    for pixel in source[..first_count * 4].chunks_exact(4) {
        let pixel = premultiply(pixel);
        for channel in 0..4 {
            sums[channel] += pixel[channel];
        }
    }
    let (first, remaining) = output.split_at_mut(4);
    write_sum(first, sums);

    // Split at the atlas edges once per row. The interior loop then only adds
    // the entering sample and removes the leaving sample, with no prefix table
    // or per-pixel coordinate checks. Kernels wider than the atlas can also
    // have a constant middle section with neither an entering nor leaving byte.
    let incoming_count = source.len() / 4 - first_count;
    let left_count = (left_padding as usize).min(remaining.len() / 4);
    let (left, remaining) = remaining.split_at_mut(left_count * 4);
    let (growing, covered) = left.split_at_mut(left_count.min(incoming_count) * 4);
    let mut entering = source[first_count * 4..].chunks_exact(4);
    let mut leaving = source.chunks_exact(4);
    for (pixel, incoming) in growing.chunks_exact_mut(4).zip(entering.by_ref()) {
        let incoming = premultiply(incoming);
        for channel in 0..4 {
            sums[channel] += incoming[channel];
        }
        write_sum(pixel, sums);
    }
    for pixel in covered.chunks_exact_mut(4) {
        write_sum(pixel, sums);
    }
    let (sliding, shrinking) =
        remaining.split_at_mut(incoming_count.saturating_sub(left_count) * 4);
    for ((pixel, incoming), outgoing) in sliding
        .chunks_exact_mut(4)
        .zip(entering)
        .zip(leaving.by_ref())
    {
        let incoming = premultiply(incoming);
        let outgoing = premultiply(outgoing);
        for channel in 0..4 {
            sums[channel] += incoming[channel];
            sums[channel] -= outgoing[channel];
        }
        write_sum(pixel, sums);
    }
    for (pixel, outgoing) in shrinking.chunks_exact_mut(4).zip(leaving) {
        let outgoing = premultiply(outgoing);
        for channel in 0..4 {
            sums[channel] -= outgoing[channel];
        }
        write_sum(pixel, sums);
    }
}

fn average_global_rect(
    plan: &ExportPlan,
    source: &Image,
    rect: Rect<GlobalLogical>,
    cancel: &RenderCancellation<'_>,
) -> Result<[u8; 4], RenderError> {
    let (min_x, min_y, max_x, max_y) = unclamped_pixel_bounds(plan, rect);
    let total_width = max_x.saturating_sub(min_x).max(1) as u128;
    let total_height = max_y.saturating_sub(min_y).max(1) as u128;
    let total = total_width.saturating_mul(total_height).max(1);
    let clipped_min_x = min_x.clamp(0, i64::from(source.width()));
    let clipped_min_y = min_y.clamp(0, i64::from(source.height()));
    let clipped_max_x = max_x.clamp(0, i64::from(source.width()));
    let clipped_max_y = max_y.clamp(0, i64::from(source.height()));
    let mut alpha_sum = 0_u128;
    let mut color_alpha = [0_u128; 3];
    for y in clipped_min_y..clipped_max_y {
        cancel.checkpoint()?;
        for x in clipped_min_x..clipped_max_x {
            let pixel = source.pixel(x as u32, y as u32).unwrap_or([0; 4]);
            let alpha = u128::from(pixel[3]);
            alpha_sum += alpha;
            color_alpha[0] += u128::from(pixel[0]) * alpha;
            color_alpha[1] += u128::from(pixel[1]) * alpha;
            color_alpha[2] += u128::from(pixel[2]) * alpha;
        }
    }
    if alpha_sum == 0 {
        return Ok([0; 4]);
    }
    let alpha = ((alpha_sum + total / 2) / total).min(255) as u8;
    if alpha == 0 {
        return Ok([0; 4]);
    }
    Ok([
        ((color_alpha[0] + alpha_sum / 2) / alpha_sum).min(255) as u8,
        ((color_alpha[1] + alpha_sum / 2) / alpha_sum).min(255) as u8,
        ((color_alpha[2] + alpha_sum / 2) / alpha_sum).min(255) as u8,
        alpha,
    ])
}

/// Exact rounded division for sums containing at most `kernel` byte values.
#[derive(Debug, Clone, Copy)]
struct BlurNormalizer {
    kernel: u64,
    reciprocal: u64,
}

impl BlurNormalizer {
    fn new(kernel: u64) -> Self {
        // For this bound, sum + kernel / 2 < 2^32. Multiplying that
        // numerator by floor(2^32 / kernel) fits u64 and underestimates
        // the quotient by at most one. Huge legal u32 radii retain division.
        let reciprocal = if kernel <= u64::from(u32::MAX) / 256 {
            (1_u64 << 32) / kernel
        } else {
            0
        };
        Self { kernel, reciprocal }
    }

    #[inline]
    fn normalize(self, sum: u64) -> u8 {
        debug_assert!(sum <= 255 * self.kernel);
        if self.reciprocal == 0 {
            return ((sum.saturating_add(self.kernel / 2) / self.kernel).min(255)) as u8;
        }
        let numerator = sum + self.kernel / 2;
        let quotient = (numerator * self.reciprocal) >> 32;
        let correction = u64::from(numerator - quotient * self.kernel >= self.kernel);
        (quotient + correction).min(255) as u8
    }
}

pub(super) fn unpremultiply(channel: u8, alpha: u8) -> u8 {
    if alpha == 255 {
        return channel;
    }
    ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use crate::reference::NEVER_CANCELLED;

    use super::*;

    #[test]
    fn pixelate_cache_is_fixed_size_and_eviction_only_loses_cached_work() {
        assert!(size_of::<BlockColorCache>() <= 8 * 1024);
        let mut cache = BlockColorCache::default();
        for index in 0..=PIXELATE_CACHE_ENTRIES {
            let key = (i64::try_from(index).unwrap(), 0);
            let color = [u8::try_from(index % 256).unwrap(), 2, 3, 255];
            cache.insert(key, color);
        }
        assert_eq!(cache.get((0, 0)), None);
        assert_eq!(cache.get((128, 0)), Some([128, 2, 3, 255]));
    }

    #[test]
    fn rolling_blur_row_keeps_premultiplication_rounding_and_edge_zero_padding() {
        let source = [
            255, 0, 10, 255, 200, 80, 254, 127, 250, 250, 250, 0, 0, 255, 255, 255,
        ];
        let mut output = [0; 16];
        rolling_blur_row::<false>(&source, &mut output, 2, 1, BlurNormalizer::new(3));
        assert_eq!(
            output,
            [
                118, 13, 46, 127, 118, 13, 46, 127, 33, 98, 127, 127, 0, 85, 85, 85
            ]
        );
    }

    #[test]
    fn rolling_blur_row_keeps_opaque_edges_and_whole_row_kernels_exact() {
        let source = [
            3, 8, 27, 255, 6, 16, 36, 255, 9, 24, 45, 255, 12, 32, 54, 255,
        ];
        let mut output = [0; 16];
        rolling_blur_row::<true>(&source, &mut output, 2, 1, BlurNormalizer::new(3));
        assert_eq!(
            output,
            [
                3, 8, 21, 170, 6, 16, 36, 255, 9, 24, 45, 255, 7, 19, 33, 170
            ]
        );
        rolling_blur_row::<true>(&source, &mut output, 4, 10, BlurNormalizer::new(21));
        assert_eq!(output, [1, 4, 8, 49, 1, 4, 8, 49, 1, 4, 8, 49, 1, 4, 8, 49]);
    }

    #[test]
    fn blur_normalization_matches_division_for_every_small_kernel_sum() {
        for kernel in (1_u64..=255).step_by(2) {
            let normalizer = BlurNormalizer::new(kernel);
            for sum in 0..=255 * kernel {
                assert_eq!(
                    normalizer.normalize(sum),
                    ((sum + kernel / 2) / kernel).min(255) as u8,
                    "sum {sum}, kernel {kernel}"
                );
            }
        }
    }

    #[test]
    fn blur_normalization_preserves_large_kernel_rounding_boundaries() {
        for kernel in [
            257_u64,
            65_535,
            16_777_213,
            16_777_215,
            16_777_217,
            u64::from(u32::MAX),
            u64::from(u32::MAX) + 2,
            u64::from(u32::MAX) * 2 + 1,
        ] {
            let normalizer = BlurNormalizer::new(kernel);
            for quotient in 0..=255 {
                // Visit every possible quotient and its rounding boundary,
                // without iterating over billions of equivalent remainders.
                let value = quotient * kernel;
                let boundary = value.saturating_sub(kernel / 2);
                for sum in [boundary.saturating_sub(1), boundary, boundary + 1, value] {
                    assert_eq!(
                        normalizer.normalize(sum),
                        ((sum + kernel / 2) / kernel).min(255) as u8,
                        "sum {sum}, kernel {kernel}"
                    );
                }
            }
        }
    }

    #[test]
    fn unpremultiply_matches_division_for_every_channel_and_nonzero_alpha() {
        for alpha in 1_u8..=255 {
            for channel in 0_u8..=255 {
                assert_eq!(
                    unpremultiply(channel, alpha),
                    ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255)
                        as u8,
                    "channel {channel}, alpha {alpha}"
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "attempt to divide by zero")]
    fn unpremultiply_requires_nonzero_alpha() {
        unpremultiply(0, 0);
    }

    #[test]
    fn cropped_blur_matches_direct_sampling_for_all_small_crops_and_alpha_patterns() {
        for (width, height) in [(1, 1), (2, 3), (5, 4)] {
            for alpha_pattern in 0..5 {
                let pixels = (0..width * height)
                    .flat_map(|index| {
                        let alphas = [0, 1, 2, 7, 63, 127, 128, 129, 191, 254, 255];
                        let alpha = match alpha_pattern {
                            0 | 3 | 4 => 255,
                            1 => 0,
                            _ => alphas[index as usize % alphas.len()],
                        };
                        [
                            (index * 47) as u8,
                            (index * 89 + 255) as u8,
                            (index * 137 + 17) as u8,
                            alpha,
                        ]
                    })
                    .collect::<Vec<_>>();
                let mut source = if alpha_pattern >= 3 {
                    let mut builder =
                        cookie_cutter_shared_memory::FrameBuilder::new(pixels.len()).unwrap();
                    builder.as_mut_slice().copy_from_slice(&pixels);
                    Image::from_shared_rgba_with_opacity(
                        width,
                        height,
                        builder.finish().unwrap(),
                        true,
                    )
                    .unwrap()
                } else {
                    Image::from_rgba(width, height, pixels).unwrap()
                };
                if alpha_pattern == 4 {
                    // A mutable borrow must send formerly opaque captures back
                    // through the general premultiplied-alpha row kernel.
                    source.as_rgba_mut()[3] = 7;
                }
                assert_eq!(source.known_opaque(), alpha_pattern == 3);
                for radius in [0, 1, 2, 6, 8_388_607, 8_388_608, u32::MAX / 2, u32::MAX] {
                    let expected = direct_blur_reference(&source, radius);
                    for min_y in 0..height {
                        for max_y in min_y + 1..=height {
                            for min_x in 0..width {
                                for max_x in min_x + 1..=width {
                                    let bounds = PixelBounds {
                                        min_x,
                                        min_y,
                                        max_x,
                                        max_y,
                                    };
                                    let actual = box_blur_region(
                                        &source,
                                        radius,
                                        bounds,
                                        &RenderCancellation::new(&NEVER_CANCELLED),
                                    )
                                    .unwrap();
                                    for y in min_y..max_y {
                                        for x in min_x..max_x {
                                            assert_eq!(
                                                actual.pixel(x - min_x, y - min_y),
                                                expected.pixel(x, y),
                                                "radius {radius}, alpha pattern {alpha_pattern}, \
                                                 source {width}x{height}, bounds {bounds:?}, \
                                                 pixel ({x}, {y})"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cropped_blur_matches_the_full_reference_at_edges_and_interior() {
        let pixels = (0_u8..20)
            .flat_map(|index| {
                [
                    index.wrapping_mul(11),
                    index.wrapping_mul(29),
                    index.wrapping_mul(47),
                    index.wrapping_mul(37),
                ]
            })
            .collect();
        let source = Image::from_rgba(5, 4, pixels).unwrap();
        let full = full_blur_reference(&source, 2);
        for bounds in [
            PixelBounds {
                min_x: 0,
                min_y: 0,
                max_x: 3,
                max_y: 2,
            },
            PixelBounds {
                min_x: 2,
                min_y: 1,
                max_x: 5,
                max_y: 4,
            },
            PixelBounds {
                min_x: 0,
                min_y: 0,
                max_x: 5,
                max_y: 4,
            },
        ] {
            let cropped = box_blur_region(
                &source,
                2,
                bounds,
                &RenderCancellation::new(&NEVER_CANCELLED),
            )
            .unwrap();
            for y in bounds.min_y..bounds.max_y {
                for x in bounds.min_x..bounds.max_x {
                    assert_eq!(
                        cropped.pixel(x - bounds.min_x, y - bounds.min_y),
                        full.pixel(x, y),
                        "mismatch at ({x}, {y}) for {bounds:?}"
                    );
                }
            }
        }
    }

    fn full_blur_reference(source: &Image, radius: u32) -> Image {
        let width = source.width();
        let height = source.height();
        let kernel = u64::from(radius) * 2 + 1;
        let mut horizontal = Image::transparent(width, height).unwrap();
        let mut prefix = vec![[0_u64; 4]; usize::try_from(width).unwrap() + 1];
        for y in 0..height {
            for x in 0..width {
                let pixel = source.pixel(x, y).unwrap();
                let alpha = u64::from(pixel[3]);
                let previous = prefix[usize::try_from(x).unwrap()];
                prefix[usize::try_from(x).unwrap() + 1] = [
                    previous[0] + (u64::from(pixel[0]) * alpha + 127) / 255,
                    previous[1] + (u64::from(pixel[1]) * alpha + 127) / 255,
                    previous[2] + (u64::from(pixel[2]) * alpha + 127) / 255,
                    previous[3] + alpha,
                ];
            }
            for x in 0..width {
                let left = x.saturating_sub(radius);
                let right = x.saturating_add(radius).saturating_add(1).min(width);
                let left_sum = prefix[usize::try_from(left).unwrap()];
                let right_sum = prefix[usize::try_from(right).unwrap()];
                horizontal.set_pixel(
                    x,
                    y,
                    [
                        reference_rounded_div(right_sum[0] - left_sum[0], kernel),
                        reference_rounded_div(right_sum[1] - left_sum[1], kernel),
                        reference_rounded_div(right_sum[2] - left_sum[2], kernel),
                        reference_rounded_div(right_sum[3] - left_sum[3], kernel),
                    ],
                );
            }
        }

        let mut result = Image::transparent(width, height).unwrap();
        let mut column = vec![[0_u64; 4]; usize::try_from(height).unwrap() + 1];
        for x in 0..width {
            for y in 0..height {
                let pixel = horizontal.pixel(x, y).unwrap();
                let previous = column[usize::try_from(y).unwrap()];
                column[usize::try_from(y).unwrap() + 1] = [
                    previous[0] + u64::from(pixel[0]),
                    previous[1] + u64::from(pixel[1]),
                    previous[2] + u64::from(pixel[2]),
                    previous[3] + u64::from(pixel[3]),
                ];
            }
            for y in 0..height {
                let top = y.saturating_sub(radius);
                let bottom = y.saturating_add(radius).saturating_add(1).min(height);
                let top_sum = column[usize::try_from(top).unwrap()];
                let bottom_sum = column[usize::try_from(bottom).unwrap()];
                let premultiplied = [
                    reference_rounded_div(bottom_sum[0] - top_sum[0], kernel),
                    reference_rounded_div(bottom_sum[1] - top_sum[1], kernel),
                    reference_rounded_div(bottom_sum[2] - top_sum[2], kernel),
                ];
                let alpha = reference_rounded_div(bottom_sum[3] - top_sum[3], kernel);
                result.set_pixel(
                    x,
                    y,
                    if alpha == 0 {
                        [0; 4]
                    } else {
                        [
                            reference_unpremultiply(premultiplied[0], alpha),
                            reference_unpremultiply(premultiplied[1], alpha),
                            reference_unpremultiply(premultiplied[2], alpha),
                            alpha,
                        ]
                    },
                );
            }
        }
        result
    }

    fn direct_blur_reference(source: &Image, radius: u32) -> Image {
        let kernel = u64::from(radius) * 2 + 1;
        let mut horizontal = Image::transparent(source.width(), source.height()).unwrap();
        for y in 0..source.height() {
            for x in 0..source.width() {
                let mut sums = [0_u64; 4];
                for sample_x in x.saturating_sub(radius)
                    ..x.saturating_add(radius)
                        .saturating_add(1)
                        .min(source.width())
                {
                    let pixel = source.pixel(sample_x, y).unwrap();
                    for channel in 0..3 {
                        sums[channel] +=
                            (u64::from(pixel[channel]) * u64::from(pixel[3]) + 127) / 255;
                    }
                    sums[3] += u64::from(pixel[3]);
                }
                horizontal.set_pixel(x, y, sums.map(|sum| reference_rounded_div(sum, kernel)));
            }
        }
        let mut result = Image::transparent(source.width(), source.height()).unwrap();
        for y in 0..source.height() {
            for x in 0..source.width() {
                let mut sums = [0_u64; 4];
                for sample_y in y.saturating_sub(radius)
                    ..y.saturating_add(radius)
                        .saturating_add(1)
                        .min(source.height())
                {
                    let pixel = horizontal.pixel(x, sample_y).unwrap();
                    for channel in 0..4 {
                        sums[channel] += u64::from(pixel[channel]);
                    }
                }
                let premultiplied = sums.map(|sum| reference_rounded_div(sum, kernel));
                let alpha = premultiplied[3];
                result.set_pixel(
                    x,
                    y,
                    if alpha == 0 {
                        [0; 4]
                    } else {
                        [
                            reference_unpremultiply(premultiplied[0], alpha),
                            reference_unpremultiply(premultiplied[1], alpha),
                            reference_unpremultiply(premultiplied[2], alpha),
                            alpha,
                        ]
                    },
                );
            }
        }
        result
    }

    fn reference_rounded_div(numerator: u64, denominator: u64) -> u8 {
        ((numerator.saturating_add(denominator / 2) / denominator).min(255)) as u8
    }

    fn reference_unpremultiply(channel: u8, alpha: u8) -> u8 {
        ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
    }
}
