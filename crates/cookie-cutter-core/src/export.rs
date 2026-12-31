#[cfg(test)]
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::{
    CaptureRegion, CoreError, ExportPixels, GlobalLogical, IntRect, OutputSnapshot, Rect,
    config::LimitsConfig, protected_mapping_allocation_bytes,
};

/// Connected components of intersecting capture regions, in original region order.
/// Edge and corner contact alone does not join components. Grouping precedes padding.
#[must_use]
pub fn capture_region_groups(regions: &[CaptureRegion]) -> Vec<Vec<CaptureRegion>> {
    let bounds = regions.iter().map(|region| region.rect).collect::<Vec<_>>();
    capture_region_group_indices(&bounds)
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|index| regions[index].clone())
                .collect()
        })
        .collect()
}

/// Stable connected components for unpadded region bounds, including implicit selections.
#[must_use]
pub fn capture_region_group_indices(regions: &[Rect<GlobalLogical>]) -> Vec<Vec<usize>> {
    let mut assigned = vec![false; regions.len()];
    let mut groups = Vec::new();
    for start in 0..regions.len() {
        if assigned[start] {
            continue;
        }
        assigned[start] = true;
        let mut indices = vec![start];
        let mut cursor = 0;
        while cursor < indices.len() {
            let current = indices[cursor];
            for next in 0..regions.len() {
                if !assigned[next] && regions[current].intersects(regions[next]) {
                    assigned[next] = true;
                    indices.push(next);
                }
            }
            cursor += 1;
        }
        indices.sort_unstable();
        groups.push(indices);
    }
    groups
}

/// Dense 8-bit inclusion mask for the final export canvas.
///
/// V1 regions are axis-aligned. Pixels conservatively touched by the selected
/// union are `255`; transparent gaps are `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PixelMask {
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}

impl PixelMask {
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Bytes retained by the backing allocation, including unused Vec capacity.
    #[must_use]
    pub fn allocation_bytes(&self) -> usize {
        self.bytes.capacity()
    }

    #[must_use]
    pub fn value(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = usize::try_from(y)
            .ok()?
            .checked_mul(usize::try_from(self.width).ok()?)?
            .checked_add(usize::try_from(x).ok()?)?;
        self.bytes.get(index).copied()
    }

    #[must_use]
    pub fn opaque_pixel_count(&self) -> usize {
        self.bytes.iter().filter(|value| **value != 0).count()
    }
}

/// Immutable geometry/allocation plan consumed by every terminal output path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportPlan {
    pub bounds_gls: Rect<GlobalLogical>,
    pub bounds_eps: IntRect<ExportPixels>,
    pub export_scale_120: u32,
    pub width: u32,
    pub height: u32,
    pub clipped_regions_gls: Vec<Rect<GlobalLogical>>,
    pub intersecting_output_ids: Vec<String>,
    /// Bytes retained by the native RGBA captures supplied to the renderer.
    pub estimated_capture_rgba_bytes: u64,
    /// Bytes in the final tightly packed RGBA export image.
    pub estimated_rgba_bytes: u64,
    /// Exact byte length of the deterministic stored-DEFLATE PNG produced by
    /// the reference encoder.
    pub estimated_png_bytes: u64,
    /// Conservative peak of all image-sized allocations in render and PNG
    /// finalization, including the input captures and this plan's mask.
    pub estimated_peak_image_memory_bytes: u64,
    pub mask: PixelMask,
}

impl ExportPlan {
    #[must_use]
    pub fn export_scale(&self) -> f64 {
        f64::from(self.export_scale_120) / 120.0
    }

    #[must_use]
    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// Maximum payload for each transient text-raster working set.
    ///
    /// The reference renderer uses one allowance for the dense clipped text
    /// layout and one for the complete uncached per-glyph Swash working set.
    /// The latter is preflighted before Swash may allocate and is released
    /// before the next glyph. The peak retains one additional allowance as a
    /// conservative allocator-capacity margin.
    #[must_use]
    pub const fn maximum_text_raster_bytes(&self) -> u64 {
        self.estimated_rgba_bytes
    }
}

/// Image-memory requirements validated before the export mask is allocated.
///
/// The peak is conservative for the complete reference render and PNG graph;
/// the mask, final RGBA, and PNG values are exact payload byte counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportPlanMemoryEstimate {
    pub estimated_capture_rgba_bytes: u64,
    /// Protected mapping capacity charged for every native output image.
    pub estimated_capture_allocation_bytes: u64,
    pub estimated_mask_bytes: u64,
    pub estimated_rgba_bytes: u64,
    /// Protected mapping capacity charged for one export-sized RGBA image.
    pub estimated_rgba_allocation_bytes: u64,
    pub estimated_png_bytes: u64,
    pub estimated_peak_image_memory_bytes: u64,
    /// Peak capacity that must be reserved in addition to already charged
    /// protected capture mappings.
    pub additional_peak_image_memory_bytes: u64,
}

/// Fully validated export metadata that has not allocated its dense pixel mask.
///
/// Construction is private to [`ExportPlanner::preflight`], so building the
/// corresponding plan cannot observe geometry or estimate changes between the
/// budget check and mask allocation.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportPlanPreflight {
    bounds_gls: Rect<GlobalLogical>,
    bounds_eps: IntRect<ExportPixels>,
    export_scale_120: u32,
    width: u32,
    height: u32,
    clipped_regions_gls: Vec<Rect<GlobalLogical>>,
    intersecting_output_ids: Vec<String>,
    memory: ExportPlanMemoryEstimate,
    mask: PixelMaskPreflight,
}

impl ExportPlanPreflight {
    /// Returns the validated memory requirements without allocating the mask.
    #[must_use]
    pub const fn memory_estimate(&self) -> ExportPlanMemoryEstimate {
        self.memory
    }

    /// Allocates the mask and consumes this immutable preflight into a plan.
    #[must_use]
    pub fn build_plan(self) -> ExportPlan {
        let Self {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            memory,
            mask,
        } = self;
        ExportPlan {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            estimated_capture_rgba_bytes: memory.estimated_capture_rgba_bytes,
            estimated_rgba_bytes: memory.estimated_rgba_bytes,
            estimated_png_bytes: memory.estimated_png_bytes,
            estimated_peak_image_memory_bytes: memory.estimated_peak_image_memory_bytes,
            mask: mask.build(),
        }
    }

    /// Allocates the mask while cooperatively observing `cancel` between
    /// bounded mask-fill work units.
    ///
    /// Returns `None` when cancellation is observed. The partially initialized
    /// mask is dropped and no plan is published.
    #[must_use]
    pub fn build_plan_cancellable(self, cancel: &AtomicBool) -> Option<ExportPlan> {
        let Self {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            memory,
            mask,
        } = self;
        let mask = mask.build_cancellable(&MaskBuildCancellation::new(cancel))?;
        Some(ExportPlan {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            estimated_capture_rgba_bytes: memory.estimated_capture_rgba_bytes,
            estimated_rgba_bytes: memory.estimated_rgba_bytes,
            estimated_png_bytes: memory.estimated_png_bytes,
            estimated_peak_image_memory_bytes: memory.estimated_peak_image_memory_bytes,
            mask,
        })
    }

    #[cfg(test)]
    fn build_plan_cancelling_after_checks(
        self,
        cancel: &AtomicBool,
        checks: usize,
    ) -> Option<ExportPlan> {
        let Self {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            memory,
            mask,
        } = self;
        let mask =
            mask.build_cancellable(&MaskBuildCancellation::cancelling_after(cancel, checks))?;
        Some(ExportPlan {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls,
            intersecting_output_ids,
            estimated_capture_rgba_bytes: memory.estimated_capture_rgba_bytes,
            estimated_rgba_bytes: memory.estimated_rgba_bytes,
            estimated_png_bytes: memory.estimated_png_bytes,
            estimated_peak_image_memory_bytes: memory.estimated_peak_image_memory_bytes,
            mask,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PixelMaskPreflight {
    width: u32,
    height: u32,
    length: usize,
    row_width: usize,
    spans: Vec<MaskSpan>,
}

impl PixelMaskPreflight {
    fn build(self) -> PixelMask {
        let mut bytes = vec![0_u8; self.length];
        for span in self.spans {
            for y in span.y0..span.y1 {
                let row_start = y * self.row_width;
                bytes[row_start + span.x0..row_start + span.x1].fill(255);
            }
        }
        PixelMask {
            width: self.width,
            height: self.height,
            bytes,
        }
    }

    fn build_cancellable(self, cancellation: &MaskBuildCancellation<'_>) -> Option<PixelMask> {
        cancellation.checkpoint()?;
        let mut bytes = vec![0_u8; self.length];
        cancellation.checkpoint()?;
        for span in self.spans {
            for y in span.y0..span.y1 {
                let row_start = y * self.row_width;
                for tile in bytes[row_start + span.x0..row_start + span.x1]
                    .chunks_mut(MASK_FILL_CANCELLATION_TILE_BYTES)
                {
                    cancellation.checkpoint()?;
                    tile.fill(255);
                }
            }
        }
        Some(PixelMask {
            width: self.width,
            height: self.height,
            bytes,
        })
    }
}

const MASK_FILL_CANCELLATION_TILE_BYTES: usize = 4096;

#[derive(Debug)]
struct MaskBuildCancellation<'a> {
    flag: &'a AtomicBool,
    #[cfg(test)]
    remaining_checks: Cell<Option<usize>>,
}

impl<'a> MaskBuildCancellation<'a> {
    const fn new(flag: &'a AtomicBool) -> Self {
        Self {
            flag,
            #[cfg(test)]
            remaining_checks: Cell::new(None),
        }
    }

    #[cfg(test)]
    const fn cancelling_after(flag: &'a AtomicBool, checks: usize) -> Self {
        Self {
            flag,
            remaining_checks: Cell::new(Some(checks)),
        }
    }

    fn checkpoint(&self) -> Option<()> {
        #[cfg(test)]
        if let Some(remaining) = self.remaining_checks.get() {
            if remaining == 0 {
                self.flag.store(true, Ordering::Release);
                self.remaining_checks.set(None);
            } else {
                self.remaining_checks.set(Some(remaining - 1));
            }
        }
        (!self.flag.load(Ordering::Acquire)).then_some(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MaskSpan {
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
}

/// Maximum payload per IDAT chunk in the deterministic PNG encoder.
///
/// Keeping chunks modest lets the encoder stream directly into its exact-size
/// destination without ever materializing a second compressed image.
pub const STORED_PNG_IDAT_PAYLOAD_BYTES: u64 = 1024 * 1024;

const PNG_FIXED_BYTES: u64 = 58;
const DEFLATE_STORED_BLOCK_BYTES: u64 = u16::MAX as u64;
const PIXELATE_CACHE_BYTES: u64 = 8 * 1024;

/// Returns the exact encoded byte length of the reference stored-DEFLATE PNG.
///
/// The format has one filter byte per row, five bytes per DEFLATE stored block,
/// a six-byte zlib wrapper, fixed PNG chunks, and twelve framing bytes for each
/// IDAT chunk.
pub fn stored_png_encoded_bytes(width: u32, height: u32) -> Result<u64, CoreError> {
    let zlib = stored_png_zlib_bytes(width, height)?;
    let idat_chunks = checked_ceil_div(zlib, STORED_PNG_IDAT_PAYLOAD_BYTES)?;
    zlib.checked_add(
        idat_chunks
            .checked_mul(12)
            .ok_or_else(image_memory_overflow)?,
    )
    .and_then(|bytes| bytes.checked_add(PNG_FIXED_BYTES))
    .ok_or_else(image_memory_overflow)
}

/// Returns the exact zlib payload length inside the deterministic PNG.
pub fn stored_png_zlib_bytes(width: u32, height: u32) -> Result<u64, CoreError> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(image_memory_overflow)?;
    let rgba = pixels.checked_mul(4).ok_or_else(image_memory_overflow)?;
    let filtered = rgba
        .checked_add(u64::from(height))
        .ok_or_else(image_memory_overflow)?;
    let stored_blocks = checked_ceil_div(filtered, DEFLATE_STORED_BLOCK_BYTES)?;
    filtered
        .checked_add(
            stored_blocks
                .checked_mul(5)
                .ok_or_else(image_memory_overflow)?,
        )
        .and_then(|bytes| bytes.checked_add(6))
        .ok_or_else(image_memory_overflow)
}

#[derive(Debug, Clone, Copy)]
pub struct ExportPlanner<'a> {
    limits: &'a LimitsConfig,
}

/// Shared preview/export geometry, without image allocation or export limits.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureRegionGeometry {
    pub export_scale_120: u32,
    pub clipped_regions_gls: Vec<Rect<GlobalLogical>>,
    pub intersecting_output_ids: Vec<String>,
}

/// Shared subpixel expansion for export planning and animated padding guides.
pub fn expanded_capture_region(
    region: Rect<GlobalLogical>,
    padding_pixels: f64,
    export_scale_120: u32,
) -> Result<Rect<GlobalLogical>, CoreError> {
    let padding = padding_pixels * 120.0 / f64::from(export_scale_120);
    Rect::from_min_max(
        crate::Point::new(region.min.x - padding, region.min.y - padding),
        crate::Point::new(region.max.x + padding, region.max.y + padding),
    )
}

/// Expands regions in final output pixels and clips them to captured outputs.
/// The scale is chosen from the original regions, exactly as for export.
pub fn capture_region_geometry(
    regions: &[Rect<GlobalLogical>],
    outputs: &[OutputSnapshot],
    padding_pixels: u32,
) -> Result<CaptureRegionGeometry, CoreError> {
    if regions.is_empty() || regions.iter().all(|region| region.is_empty()) {
        return Err(CoreError::NoCaptureRegion);
    }
    if outputs.is_empty() {
        return Err(CoreError::NoOutput);
    }
    for region in regions {
        region.min.validate()?;
        region.max.validate()?;
        if region.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "capture region must be non-empty",
            ));
        }
    }
    let export_scale_120 = outputs
        .iter()
        .filter(|output| {
            regions
                .iter()
                .any(|region| region.intersection(output.logical_rect).is_some())
        })
        .map(|output| output.fractional_scale_120)
        .max()
        .ok_or(CoreError::NoCaptureRegion)?;
    let mut clipped_regions_gls = Vec::new();
    let mut intersecting_output_ids = Vec::new();
    for output in outputs {
        let before = clipped_regions_gls.len();
        for region in regions {
            let expanded =
                expanded_capture_region(*region, f64::from(padding_pixels), export_scale_120)?;
            if let Some(clipped) = expanded.intersection(output.logical_rect) {
                clipped_regions_gls.push(clipped);
            }
        }
        if clipped_regions_gls.len() != before {
            intersecting_output_ids.push(output.stable_id.clone());
        }
    }
    Ok(CaptureRegionGeometry {
        export_scale_120,
        clipped_regions_gls,
        intersecting_output_ids,
    })
}

impl<'a> ExportPlanner<'a> {
    #[must_use]
    pub const fn new(limits: &'a LimitsConfig) -> Self {
        Self { limits }
    }

    pub fn plan(
        &self,
        regions: &[CaptureRegion],
        outputs: &[OutputSnapshot],
    ) -> Result<ExportPlan, CoreError> {
        self.preflight(regions, outputs)
            .map(ExportPlanPreflight::build_plan)
    }

    pub fn plan_with_padding(
        &self,
        regions: &[CaptureRegion],
        outputs: &[OutputSnapshot],
        padding_pixels: u32,
    ) -> Result<ExportPlan, CoreError> {
        self.preflight_with_padding(regions, outputs, padding_pixels)
            .map(ExportPlanPreflight::build_plan)
    }

    /// Validates geometry and computes exact/conservative image-memory needs
    /// without allocating the dense export mask.
    ///
    /// # Errors
    ///
    /// Returns the same geometry and resource-limit errors as [`Self::plan`].
    pub fn preflight(
        &self,
        regions: &[CaptureRegion],
        outputs: &[OutputSnapshot],
    ) -> Result<ExportPlanPreflight, CoreError> {
        self.preflight_with_padding(regions, outputs, 0)
    }

    /// Expands every capture region independently by `padding_pixels` in the
    /// final export pixel grid before forming the region union.
    pub fn preflight_with_padding(
        &self,
        regions: &[CaptureRegion],
        outputs: &[OutputSnapshot],
        padding_pixels: u32,
    ) -> Result<ExportPlanPreflight, CoreError> {
        if regions.is_empty() || regions.iter().all(|region| region.rect.is_empty()) {
            return Err(CoreError::NoCaptureRegion);
        }
        if outputs.is_empty() {
            return Err(CoreError::NoOutput);
        }
        let (capture_pixels, estimated_capture_allocation_bytes) = self.check_outputs(outputs)?;

        let CaptureRegionGeometry {
            export_scale_120,
            clipped_regions_gls: clipped_regions,
            intersecting_output_ids: intersecting_outputs,
        } = capture_region_geometry(
            &regions.iter().map(|region| region.rect).collect::<Vec<_>>(),
            outputs,
            padding_pixels,
        )?;

        let bounds_gls = clipped_regions
            .iter()
            .copied()
            .reduce(Rect::union_bounds)
            .ok_or(CoreError::NoCaptureRegion)?;
        let scale = f64::from(export_scale_120) / 120.0;
        let bounds_eps = scale_rect_to_global_pixels(bounds_gls, scale)?;
        let width_u64 = bounds_eps.width();
        let height_u64 = bounds_eps.height();
        let maximum_dimension = u64::from(self.limits.maximum_image_dimension);
        check_limit("export_width", width_u64, maximum_dimension)?;
        check_limit("export_height", height_u64, maximum_dimension)?;
        let pixel_count = width_u64
            .checked_mul(height_u64)
            .ok_or(CoreError::ResourceLimit {
                resource: "export_pixels",
                required: u64::MAX,
                limit: self.limits.maximum_export_pixels(),
            })?;
        check_limit(
            "export_pixels",
            pixel_count,
            self.limits.maximum_export_pixels(),
        )?;
        let estimated_rgba_bytes = pixel_count.checked_mul(4).ok_or(CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: u64::MAX,
            limit: self.limits.maximum_image_memory_bytes(),
        })?;
        let estimated_rgba_allocation_bytes =
            protected_mapping_allocation_bytes(estimated_rgba_bytes)
                .ok_or_else(image_memory_overflow)?;
        let estimated_capture_rgba_bytes = capture_pixels
            .checked_mul(4)
            .ok_or_else(image_memory_overflow)?;
        let width = u32::try_from(width_u64).map_err(|_| CoreError::ResourceLimit {
            resource: "export_width",
            required: width_u64,
            limit: u64::from(u32::MAX),
        })?;
        let height = u32::try_from(height_u64).map_err(|_| CoreError::ResourceLimit {
            resource: "export_height",
            required: height_u64,
            limit: u64::from(u32::MAX),
        })?;
        let estimated_png_bytes = stored_png_encoded_bytes(width, height)?;
        let estimated_peak_image_memory_bytes = estimate_peak_image_memory_bytes(
            capture_pixels,
            estimated_capture_allocation_bytes,
            pixel_count,
            estimated_rgba_allocation_bytes,
            width_u64,
            height_u64,
            estimated_png_bytes,
        )?;
        check_limit(
            "image_memory_bytes",
            estimated_peak_image_memory_bytes,
            self.limits.maximum_image_memory_bytes(),
        )?;
        let mask = preflight_mask(width, height, bounds_eps, &clipped_regions, scale)?;
        let additional_peak_image_memory_bytes = estimated_peak_image_memory_bytes
            .checked_sub(estimated_capture_allocation_bytes)
            .ok_or_else(image_memory_overflow)?;

        Ok(ExportPlanPreflight {
            bounds_gls,
            bounds_eps,
            export_scale_120,
            width,
            height,
            clipped_regions_gls: clipped_regions,
            intersecting_output_ids: intersecting_outputs,
            memory: ExportPlanMemoryEstimate {
                estimated_capture_rgba_bytes,
                estimated_capture_allocation_bytes,
                estimated_mask_bytes: pixel_count,
                estimated_rgba_bytes,
                estimated_rgba_allocation_bytes,
                estimated_png_bytes,
                estimated_peak_image_memory_bytes,
                additional_peak_image_memory_bytes,
            },
            mask,
        })
    }

    fn check_outputs(self, outputs: &[OutputSnapshot]) -> Result<(u64, u64), CoreError> {
        let mut capture_pixels = 0_u64;
        let mut capture_allocation_bytes = 0_u64;
        for (index, output) in outputs.iter().enumerate() {
            output.validate()?;
            if outputs[..index]
                .iter()
                .any(|existing| existing.stable_id == output.stable_id)
            {
                return Err(CoreError::DuplicateId);
            }
            let output_pixels = output.physical_pixel_count()?;
            capture_pixels =
                capture_pixels
                    .checked_add(output_pixels)
                    .ok_or(CoreError::ResourceLimit {
                        resource: "capture_pixels",
                        required: u64::MAX,
                        limit: self.limits.maximum_capture_pixels(),
                    })?;
            let output_payload_bytes = output_pixels
                .checked_mul(4)
                .ok_or_else(image_memory_overflow)?;
            let output_allocation_bytes = protected_mapping_allocation_bytes(output_payload_bytes)
                .ok_or_else(image_memory_overflow)?;
            capture_allocation_bytes = capture_allocation_bytes
                .checked_add(output_allocation_bytes)
                .ok_or_else(image_memory_overflow)?;
        }
        check_limit(
            "capture_pixels",
            capture_pixels,
            self.limits.maximum_capture_pixels(),
        )?;
        Ok((capture_pixels, capture_allocation_bytes))
    }
}

fn estimate_peak_image_memory_bytes(
    capture_pixels: u64,
    capture_allocation_bytes: u64,
    export_pixels: u64,
    export_allocation_bytes: u64,
    export_width: u64,
    export_height: u64,
    png_bytes: u64,
) -> Result<u64, CoreError> {
    // Strong-effect preparation retains the original captures, a second RGBA
    // source atlas, one byte per native capture texel, the plan mask, two RGBA
    // atlases, and the export effect mask.
    let strong_effect_preparation = capture_allocation_bytes
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(capture_pixels))
        .and_then(|bytes| bytes.checked_add(export_pixels.checked_mul(2)?))
        .and_then(|bytes| bytes.checked_add(export_allocation_bytes.checked_mul(2)?))
        .ok_or_else(image_memory_overflow)?;

    // A blur retains source/result/effect-source/horizontal/filtered RGBA export
    // images plus the plan mask. Its separable prefix scratch is one
    // [u64; 4] entry per element of the longer image dimension, plus a
    // sentinel. Captures remain retained by the caller.
    let blur_scratch = export_width
        .max(export_height)
        .checked_add(1)
        .and_then(|length| length.checked_mul(32))
        .ok_or_else(image_memory_overflow)?;
    let ordinary_blur = capture_allocation_bytes
        .checked_add(
            export_allocation_bytes
                .checked_mul(4)
                .ok_or_else(image_memory_overflow)?,
        )
        .and_then(|bytes| bytes.checked_add(export_pixels))
        .and_then(|bytes| bytes.checked_add(blur_scratch))
        .ok_or_else(image_memory_overflow)?;

    // Pixelation has no image-sized scratch, only a fixed block-color cache.
    let ordinary_pixelate = capture_allocation_bytes
        .checked_add(
            export_allocation_bytes
                .checked_mul(2)
                .ok_or_else(image_memory_overflow)?,
        )
        .and_then(|bytes| bytes.checked_add(export_pixels))
        .and_then(|bytes| bytes.checked_add(PIXELATE_CACHE_BYTES))
        .ok_or_else(image_memory_overflow)?;

    // Annotation rendering retains the plan mask, result RGBA, and annotation
    // RGBA layer (9 bytes per export pixel). Shaped text adds one dense clipped
    // RGBA layout and one preflight-bounded per-glyph Swash working set. Both
    // are capped at one final RGBA export payload; the Swash set is released
    // before the next glyph. One further RGBA allowance covers conservative
    // allocator-capacity margin without relying on a persistent glyph cache.
    let ordinary_text = capture_allocation_bytes
        .checked_add(
            export_allocation_bytes
                .checked_mul(2)
                .ok_or_else(image_memory_overflow)?,
        )
        .and_then(|bytes| bytes.checked_add(export_pixels.checked_mul(13)?))
        .ok_or_else(image_memory_overflow)?;

    // PNG finalization retains captures, the plan mask, the final RGBA image,
    // and one exact-sized encoded destination. Converting that Vec into the
    // immutable Arc<[u8]> handed to terminal actions can briefly retain both
    // allocations, so charge two complete PNG payloads. The custom encoder
    // itself uses only constant-size stack state in addition to these buffers.
    let png_finalization = capture_allocation_bytes
        .checked_add(export_allocation_bytes)
        .and_then(|bytes| bytes.checked_add(export_pixels))
        .and_then(|bytes| bytes.checked_add(png_bytes.checked_mul(2)?))
        .ok_or_else(image_memory_overflow)?;

    Ok(strong_effect_preparation
        .max(ordinary_blur)
        .max(ordinary_pixelate)
        .max(ordinary_text)
        .max(png_finalization))
}

fn checked_ceil_div(value: u64, divisor: u64) -> Result<u64, CoreError> {
    value
        .checked_add(divisor - 1)
        .map(|adjusted| adjusted / divisor)
        .ok_or_else(image_memory_overflow)
}

fn image_memory_overflow() -> CoreError {
    CoreError::ResourceLimit {
        resource: "image_memory_bytes",
        required: u64::MAX,
        limit: u64::MAX - 1,
    }
}

fn scale_rect_to_global_pixels(
    rect: Rect<GlobalLogical>,
    scale: f64,
) -> Result<IntRect<ExportPixels>, CoreError> {
    let min_x = checked_floor_i64(rect.min.x * scale)?;
    let min_y = checked_floor_i64(rect.min.y * scale)?;
    let max_x = checked_ceil_i64(rect.max.x * scale)?;
    let max_y = checked_ceil_i64(rect.max.y * scale)?;
    IntRect::new(min_x, min_y, max_x, max_y)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the finite range check precedes the intentional rounded pixel conversion"
)]
fn checked_floor_i64(value: f64) -> Result<i64, CoreError> {
    if !value.is_finite() {
        return Err(CoreError::NonFiniteValue("scaled export coordinate"));
    }
    let value = value.floor();
    if value < i64::MIN as f64 || value > i64::MAX as f64 {
        return Err(CoreError::ResourceLimit {
            resource: "export_coordinate",
            required: u64::MAX,
            limit: i64::MAX as u64,
        });
    }
    Ok(value as i64)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the finite range check precedes the intentional rounded pixel conversion"
)]
fn checked_ceil_i64(value: f64) -> Result<i64, CoreError> {
    if !value.is_finite() {
        return Err(CoreError::NonFiniteValue("scaled export coordinate"));
    }
    let value = value.ceil();
    if value < i64::MIN as f64 || value > i64::MAX as f64 {
        return Err(CoreError::ResourceLimit {
            resource: "export_coordinate",
            required: u64::MAX,
            limit: i64::MAX as u64,
        });
    }
    Ok(value as i64)
}

fn preflight_mask(
    width: u32,
    height: u32,
    bounds: IntRect<ExportPixels>,
    clipped_regions: &[Rect<GlobalLogical>],
    scale: f64,
) -> Result<PixelMaskPreflight, CoreError> {
    let length_u64 =
        u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or(CoreError::ResourceLimit {
                resource: "mask_bytes",
                required: u64::MAX,
                limit: u64::MAX - 1,
            })?;
    let length = usize::try_from(length_u64).map_err(|_| CoreError::ResourceLimit {
        resource: "mask_bytes",
        required: length_u64,
        limit: usize::MAX as u64,
    })?;
    let row_width = usize::try_from(width).map_err(|_| CoreError::ResourceLimit {
        resource: "mask_width",
        required: u64::from(width),
        limit: usize::MAX as u64,
    })?;
    let mut spans = Vec::with_capacity(clipped_regions.len());
    for rect in clipped_regions {
        let pixels = scale_rect_to_global_pixels(*rect, scale)?;
        let local_min_x = pixels
            .min_x
            .checked_sub(bounds.min_x)
            .and_then(|coordinate| u64::try_from(coordinate).ok())
            .ok_or(CoreError::InvalidGeometry(
                "mask x coordinate precedes bounds",
            ))?;
        let local_min_y = pixels
            .min_y
            .checked_sub(bounds.min_y)
            .and_then(|coordinate| u64::try_from(coordinate).ok())
            .ok_or(CoreError::InvalidGeometry(
                "mask y coordinate precedes bounds",
            ))?;
        let local_max_x = pixels
            .max_x
            .checked_sub(bounds.min_x)
            .and_then(|coordinate| u64::try_from(coordinate).ok())
            .ok_or(CoreError::InvalidGeometry(
                "mask x coordinate precedes bounds",
            ))?;
        let local_max_y = pixels
            .max_y
            .checked_sub(bounds.min_y)
            .and_then(|coordinate| u64::try_from(coordinate).ok())
            .ok_or(CoreError::InvalidGeometry(
                "mask y coordinate precedes bounds",
            ))?;
        let x0 = usize::try_from(local_min_x.min(u64::from(width))).map_err(|_| {
            CoreError::InvalidGeometry("mask x coordinate does not fit address space")
        })?;
        let x1 = usize::try_from(local_max_x.min(u64::from(width))).map_err(|_| {
            CoreError::InvalidGeometry("mask x coordinate does not fit address space")
        })?;
        let y0 = usize::try_from(local_min_y.min(u64::from(height))).map_err(|_| {
            CoreError::InvalidGeometry("mask y coordinate does not fit address space")
        })?;
        let y1 = usize::try_from(local_max_y.min(u64::from(height))).map_err(|_| {
            CoreError::InvalidGeometry("mask y coordinate does not fit address space")
        })?;
        if x0 > x1 || y0 > y1 {
            return Err(CoreError::InvalidGeometry(
                "mask span endpoints are reversed",
            ));
        }
        if y0 < y1 {
            let last_row = y1 - 1;
            let end = last_row
                .checked_mul(row_width)
                .and_then(|offset| offset.checked_add(x1))
                .ok_or(CoreError::InvalidGeometry("mask row offset overflow"))?;
            if end > length {
                return Err(CoreError::InvalidGeometry(
                    "mask row extends beyond allocation",
                ));
            }
        }
        spans.push(MaskSpan { x0, x1, y0, y1 });
    }
    Ok(PixelMaskPreflight {
        width,
        height,
        length,
        row_width,
        spans,
    })
}

fn check_limit(resource: &'static str, required: u64, limit: u64) -> Result<(), CoreError> {
    if required > limit {
        Err(CoreError::ResourceLimit {
            resource,
            required,
            limit,
        })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorDescription, ErrorCode, OutputTransform};

    fn output(id: &str, x: f64, width: u32, scale_120: u32) -> OutputSnapshot {
        let physical_width = u32::try_from(u64::from(width) * u64::from(scale_120) / 120).unwrap();
        let physical_height = u32::try_from(10_u64 * u64::from(scale_120) / 120).unwrap();
        OutputSnapshot::new(
            id,
            Rect::from_xywh(x, 0.0, f64::from(width), 10.0).unwrap(),
            physical_width,
            physical_height,
            OutputTransform::Normal,
            scale_120,
            ColorDescription::Srgb,
        )
        .unwrap()
    }

    fn region(x: f64, y: f64, width: f64, height: f64) -> CaptureRegion {
        CaptureRegion::new(Rect::from_xywh(x, y, width, height).unwrap()).unwrap()
    }

    #[test]
    fn capture_groups_merge_transitive_overlaps_but_not_touching_edges() {
        let a = region(0., 0., 10., 10.);
        let b = region(8., 0., 10., 10.);
        let c = region(16., 0., 10., 10.);
        let touching = region(26., 0., 10., 10.);
        let contained = region(1., 1., 2., 2.);
        assert_eq!(capture_region_groups(&[]), Vec::<Vec<CaptureRegion>>::new());
        assert_eq!(
            capture_region_groups(&[
                a.clone(),
                c.clone(),
                touching.clone(),
                b.clone(),
                contained.clone()
            ]),
            vec![
                vec![a.clone(), c.clone(), b.clone(), contained],
                vec![touching.clone()]
            ]
        );
        assert_eq!(
            capture_region_groups(&[a.clone(), a.clone()]),
            vec![vec![a.clone(), a]]
        );
        assert_eq!(
            capture_region_groups(&[touching.clone(), c.clone(), b.clone()]),
            vec![vec![touching], vec![c, b]]
        );
    }

    #[test]
    fn one_region_produces_an_opaque_tight_mask() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(1.0, 2.0, 4.0, 3.0)],
                &[output("one", 0.0, 10, 120)],
            )
            .unwrap();
        assert_eq!((plan.width, plan.height), (4, 3));
        assert_eq!(plan.mask.opaque_pixel_count(), 12);
        assert!(plan.mask.as_bytes().iter().all(|value| *value == 255));
    }

    #[test]
    fn padding_expands_each_region_before_the_union() {
        let limits = LimitsConfig::default();
        let planner = ExportPlanner::new(&limits);
        let outputs = [output("one", 0.0, 30, 120)];
        let regions = [region(5.0, 3.0, 2.0, 2.0), region(20.0, 3.0, 2.0, 2.0)];
        let plain = planner.plan(&regions, &outputs).unwrap();
        let padded = planner.plan_with_padding(&regions, &outputs, 2).unwrap();

        assert_eq!((plain.width, plain.height), (17, 2));
        assert_eq!((padded.width, padded.height), (21, 6));
        assert_eq!(padded.mask.opaque_pixel_count(), 72);
        assert_eq!(padded.mask.value(8, 2), Some(0));
        assert_eq!(padded.mask.value(15, 2), Some(255));
        assert_eq!(
            planner.plan_with_padding(&regions, &outputs, 0).unwrap(),
            plain
        );
    }

    #[test]
    fn padding_clips_at_capture_edges_without_filling_monitor_gaps() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan_with_padding(
                &[region(0.0, 2.0, 2.0, 2.0)],
                &[output("left", 0.0, 3, 120), output("right", 6.0, 3, 120)],
                7,
            )
            .unwrap();
        assert_eq!((plan.width, plan.height), (9, 10));
        assert_eq!(plan.mask.value(4, 2), Some(0));
        assert_eq!(plan.mask.value(7, 2), Some(255));
    }

    #[test]
    fn padding_amount_uses_export_pixels_on_fractional_scale() {
        let limits = LimitsConfig::default();
        let output = output("fractional", 0.0, 10, 180);
        let region = region(2.0, 2.0, 2.0, 2.0);
        let planner = ExportPlanner::new(&limits);
        let plain = planner
            .plan(std::slice::from_ref(&region), std::slice::from_ref(&output))
            .unwrap();
        let padded = planner.plan_with_padding(&[region], &[output], 2).unwrap();

        assert_eq!((plain.width, plain.height), (3, 3));
        assert_eq!((padded.width, padded.height), (7, 7));
    }

    #[test]
    fn preview_geometry_matches_export_at_mixed_scales_and_monitor_gaps() {
        let limits = LimitsConfig::default();
        let outputs = [output("left", -10., 10, 150), output("right", 5., 10, 240)];
        let regions = [region(-8., 2., 4., 3.), region(6., 2., 4., 3.)];
        let rects = regions.iter().map(|region| region.rect).collect::<Vec<_>>();
        for padding in [0, 4, 16, 64] {
            let preview = capture_region_geometry(&rects, &outputs, padding).unwrap();
            let export = ExportPlanner::new(&limits)
                .plan_with_padding(&regions, &outputs, padding)
                .unwrap();
            assert_eq!(preview.export_scale_120, export.export_scale_120);
            assert_eq!(preview.clipped_regions_gls, export.clipped_regions_gls);
            assert_eq!(
                preview.intersecting_output_ids,
                export.intersecting_output_ids
            );
            assert!(
                preview
                    .clipped_regions_gls
                    .iter()
                    .all(|rect| rect.max.x <= 0. || rect.min.x >= 5.)
            );
        }
    }

    #[test]
    fn cancellable_plan_build_stops_during_mask_fill() {
        let limits = LimitsConfig::default();
        let preflight = ExportPlanner::new(&limits)
            .preflight(
                &[region(1.0, 0.0, 4.0, 10.0)],
                &[output("one", 0.0, 10, 120)],
            )
            .unwrap();
        let cancel = AtomicBool::new(false);

        let plan = preflight.build_plan_cancelling_after_checks(&cancel, 3);

        assert!(plan.is_none());
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn capture_mapping_rounding_is_charged_per_output_not_after_aggregation() {
        let limits = LimitsConfig::default();
        let outputs = [output("left", 0.0, 1, 120), output("right", 1.0, 1, 120)];
        let memory = ExportPlanner::new(&limits)
            .preflight(&[region(0.0, 0.0, 2.0, 10.0)], &outputs)
            .unwrap()
            .memory_estimate();

        assert_eq!(memory.estimated_capture_rgba_bytes, 80);
        assert_eq!(memory.estimated_capture_allocation_bytes, 131_072);
        assert_eq!(memory.estimated_rgba_bytes, 80);
        assert_eq!(memory.estimated_rgba_allocation_bytes, 65_536);
        assert_eq!(
            memory.additional_peak_image_memory_bytes + memory.estimated_capture_allocation_bytes,
            memory.estimated_peak_image_memory_bytes
        );
    }

    #[test]
    fn preflight_estimates_without_mask_and_builds_the_authoritative_plan() {
        let limits = LimitsConfig::default();
        let regions = [region(-1.5, 0.0, 2.0, 2.0), region(2.0, 0.0, 1.0, 2.0)];
        let outputs = [output("left", -5.0, 5, 120), output("right", 0.0, 5, 180)];
        let planner = ExportPlanner::new(&limits);

        let preflight = planner.preflight(&regions, &outputs).unwrap();
        let memory = preflight.memory_estimate();
        let plan_from_preflight = preflight.build_plan();
        let direct_plan = planner.plan(&regions, &outputs).unwrap();

        assert_eq!(plan_from_preflight, direct_plan);
        assert_eq!(
            memory.estimated_mask_bytes,
            u64::try_from(plan_from_preflight.mask.allocation_bytes()).unwrap()
        );
        assert_eq!(
            memory.estimated_rgba_bytes,
            plan_from_preflight.pixel_count() * 4
        );
        assert_eq!(
            plan_from_preflight.maximum_text_raster_bytes(),
            memory.estimated_rgba_bytes
        );
        let annotation_text_peak = memory
            .estimated_capture_allocation_bytes
            .checked_add(memory.estimated_rgba_allocation_bytes * 2)
            .and_then(|bytes| bytes.checked_add(plan_from_preflight.pixel_count()))
            .and_then(|bytes| {
                bytes.checked_add(plan_from_preflight.maximum_text_raster_bytes() * 3)
            })
            .unwrap();
        assert!(memory.estimated_peak_image_memory_bytes >= annotation_text_peak);
        assert_eq!(
            memory.additional_peak_image_memory_bytes + memory.estimated_capture_allocation_bytes,
            memory.estimated_peak_image_memory_bytes
        );
    }

    #[test]
    fn disjoint_regions_preserve_transparent_relative_gap() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(0.0, 0.0, 2.0, 2.0), region(4.0, 0.0, 2.0, 2.0)],
                &[output("one", 0.0, 10, 120)],
            )
            .unwrap();
        assert_eq!((plan.width, plan.height), (6, 2));
        assert_eq!(plan.mask.opaque_pixel_count(), 8);
        for y in 0..2 {
            assert_eq!(plan.mask.value(2, y), Some(0));
            assert_eq!(plan.mask.value(3, y), Some(0));
        }
    }

    #[test]
    fn monitor_layout_gaps_are_excluded_even_when_region_spans_them() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(0.0, 0.0, 6.0, 2.0)],
                &[output("left", 0.0, 2, 120), output("right", 4.0, 2, 120)],
            )
            .unwrap();
        assert_eq!((plan.width, plan.height), (6, 2));
        assert_eq!(plan.mask.opaque_pixel_count(), 8);
        assert_eq!(plan.intersecting_output_ids, ["left", "right"]);
    }

    #[test]
    fn overlap_is_a_boolean_union_not_accumulated_coverage() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(0.0, 0.0, 4.0, 4.0), region(2.0, 0.0, 4.0, 4.0)],
                &[output("one", 0.0, 10, 120)],
            )
            .unwrap();
        assert_eq!(plan.mask.opaque_pixel_count(), 24);
    }

    #[test]
    fn generated_union_is_commutative_associative_and_idempotent_across_gaps() {
        let limits = LimitsConfig::default();
        let planner = ExportPlanner::new(&limits);
        let outputs = [
            output("left", -8.0, 5, 120),
            output("middle", -1.0, 4, 150),
            output("right", 5.0, 3, 180),
        ];
        let regions = [
            region(-7.5, 0.5, 7.0, 4.0),
            region(-2.25, 2.0, 8.0, 5.5),
            region(4.5, 1.0, 3.25, 7.0),
        ];
        let permutations = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        let baseline = planner.plan(&regions, &outputs).unwrap();

        for permutation in permutations {
            let ordered = permutation.map(|index| regions[index].clone());
            let plan = planner.plan(&ordered, &outputs).unwrap();
            assert_eq!(plan.bounds_gls, baseline.bounds_gls);
            assert_eq!(plan.bounds_eps, baseline.bounds_eps);
            assert_eq!(plan.export_scale_120, baseline.export_scale_120);
            assert_eq!(
                plan.intersecting_output_ids,
                baseline.intersecting_output_ids
            );
            assert_eq!(plan.mask, baseline.mask);
        }

        let mut duplicated = regions.to_vec();
        duplicated.push(region(-2.25, 2.0, 8.0, 5.5));
        let duplicate_plan = planner.plan(&duplicated, &outputs).unwrap();
        assert_eq!(duplicate_plan.mask, baseline.mask);
        assert_eq!(duplicate_plan.bounds_eps, baseline.bounds_eps);
        assert!(
            baseline
                .mask
                .as_bytes()
                .iter()
                .all(|value| matches!(*value, 0 | 255))
        );
        assert!(baseline.mask.as_bytes().contains(&0));
        assert!(baseline.mask.as_bytes().contains(&255));
    }

    #[test]
    fn highest_intersecting_scale_and_negative_coordinates_are_used() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(-3.5, 0.0, 7.0, 2.0)],
                &[
                    output("left", -5.0, 5, 120),
                    output("right", 0.0, 5, 180),
                    output("unused", 100.0, 5, 240),
                ],
            )
            .unwrap();
        assert_eq!(plan.export_scale_120, 180);
        assert_eq!(plan.bounds_eps.min_x, -6);
        assert_eq!(plan.bounds_eps.max_x, 6);
        assert_eq!((plan.width, plan.height), (12, 3));
    }

    #[test]
    fn region_is_clipped_to_captured_desktop() {
        let limits = LimitsConfig::default();
        let plan = ExportPlanner::new(&limits)
            .plan(
                &[region(-5.0, -5.0, 20.0, 20.0)],
                &[output("one", 0.0, 10, 120)],
            )
            .unwrap();
        assert_eq!(
            plan.bounds_gls,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap()
        );
        assert_eq!(plan.mask.opaque_pixel_count(), 100);
    }

    #[test]
    fn capture_export_dimension_and_memory_limits_fail_before_allocation() {
        let limits = LimitsConfig {
            maximum_capture_megapixels: 1,
            ..LimitsConfig::default()
        };
        let error = ExportPlanner::new(&limits)
            .plan(
                &[region(0.0, 0.0, 2.0, 2.0)],
                &[output("huge", 0.0, 200_000, 120)],
            )
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::ResourceLimit);

        let limits = LimitsConfig {
            maximum_image_dimension: 4,
            ..LimitsConfig::default()
        };
        assert_eq!(
            ExportPlanner::new(&limits)
                .plan(
                    &[region(0.0, 0.0, 5.0, 1.0)],
                    &[output("one", 0.0, 10, 120)]
                )
                .unwrap_err()
                .code(),
            ErrorCode::ResourceLimit
        );

        let limits = LimitsConfig {
            maximum_image_memory_mib: 1,
            ..LimitsConfig::default()
        };
        let large_output = OutputSnapshot::new(
            "large",
            Rect::from_xywh(0.0, 0.0, 500.0, 500.0).unwrap(),
            500,
            500,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        assert_eq!(
            ExportPlanner::new(&limits)
                .plan(&[region(0.0, 0.0, 500.0, 500.0)], &[large_output])
                .unwrap_err()
                .code(),
            ErrorCode::ResourceLimit
        );
    }

    #[test]
    fn peak_memory_limit_counts_retained_captures_atlases_scratch_and_png() {
        let output = OutputSnapshot::new(
            "square",
            Rect::from_xywh(0.0, 0.0, 225.0, 225.0).unwrap(),
            225,
            225,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let one_mib = LimitsConfig {
            maximum_image_memory_mib: 1,
            ..LimitsConfig::default()
        };
        let error = ExportPlanner::new(&one_mib)
            .plan(
                &[region(0.0, 0.0, 225.0, 225.0)],
                std::slice::from_ref(&output),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: 1_444_557,
                limit: 1_048_576,
            }
        ));

        let two_mib = LimitsConfig {
            maximum_image_memory_mib: 2,
            ..LimitsConfig::default()
        };
        let plan = ExportPlanner::new(&two_mib)
            .plan(&[region(0.0, 0.0, 225.0, 225.0)], &[output])
            .unwrap();
        assert_eq!(plan.estimated_capture_rgba_bytes, 202_500);
        assert_eq!(plan.estimated_rgba_bytes, 202_500);
        assert_eq!(plan.maximum_text_raster_bytes(), 202_500);
        assert_eq!(plan.estimated_peak_image_memory_bytes, 1_444_557);
        assert_eq!(
            plan.estimated_png_bytes,
            stored_png_encoded_bytes(225, 225).unwrap()
        );
    }

    #[test]
    fn stored_png_size_arithmetic_rejects_overflow() {
        let error = stored_png_encoded_bytes(u32::MAX, u32::MAX).unwrap_err();
        assert_eq!(error.code(), ErrorCode::ResourceLimit);
    }

    #[test]
    fn missing_or_outside_selection_is_not_full_desktop_capture() {
        let limits = LimitsConfig::default();
        let planner = ExportPlanner::new(&limits);
        assert_eq!(
            planner
                .plan(&[], &[output("one", 0.0, 10, 120)])
                .unwrap_err()
                .code(),
            ErrorCode::NoCaptureRegion
        );
        assert_eq!(
            planner
                .plan(
                    &[region(20.0, 20.0, 2.0, 2.0)],
                    &[output("one", 0.0, 10, 120)]
                )
                .unwrap_err()
                .code(),
            ErrorCode::NoCaptureRegion
        );
    }
}
