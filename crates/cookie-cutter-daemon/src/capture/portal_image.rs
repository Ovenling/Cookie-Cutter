//! Map a portal's composited desktop image back onto named logical outputs.
use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use cookie_cutter_core::{
    ColorDescription, CoreError, ImageMemoryBudget, OutputSnapshot, OutputTransform, Point, Rect,
    config::Config, protected_mapping_allocation_bytes,
};
use cookie_cutter_render::CapturedOutput;
use cookie_cutter_wayland::{CaptureBackend, DiscoverySnapshot};

use super::{
    CapturePreparationError, CapturePresentation, PreparedCapture, check_cancelled,
    decode_import_pixbuf, import_presentations, pixbuf_to_rgba,
};

/// Decode a whole-desktop portal screenshot using the same bounded decoder as
/// imports. Portal pixels are already transformed into desktop orientation.
///
/// # Errors
/// Rejects missing geometry, inconsistent image extent, excessive allocations,
/// malformed images and cancellation without publishing partial outputs.
pub fn prepare_portal_capture(
    path: &Path,
    discovery: &DiscoverySnapshot,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<PreparedCapture, CapturePreparationError> {
    check_cancelled(Some(cancel))?;
    let mut presentations = import_presentations(&discovery.outputs)?;
    if presentations.len() > 32 {
        return Err(CoreError::ResourceLimit {
            resource: "capture_outputs",
            required: presentations.len() as u64,
            limit: 32,
        }
        .into());
    }
    let (pixbuf, mut reservation) = decode_import_pixbuf(path, config, memory_budget, 0, cancel)?;
    let width = u32::try_from(pixbuf.width())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let height = u32::try_from(pixbuf.height())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let (scale_120, crops) = crop_layout(&presentations, width, height)?;
    let retained = crops.iter().try_fold(0_u64, |total, &(_, _, w, h)| {
        protected_mapping_allocation_bytes(u64::from(w) * u64::from(h) * 4)
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })
    })?;
    let pixels: u64 = crops
        .iter()
        .map(|&(_, _, w, h)| u64::from(w) * u64::from(h))
        .sum();
    if pixels > config.limits.maximum_capture_pixels() {
        return Err(CoreError::ResourceLimit {
            resource: "capture_pixels",
            required: pixels,
            limit: config.limits.maximum_capture_pixels(),
        }
        .into());
    }
    // Subpixbufs share the decoded image, but read_pixel_bytes() can copy a
    // mutable crop into GBytes. Include its inherited full-image rowstride;
    // one complete decoded image is a conservative bound on that temporary copy.
    let decoded_bytes = u64::try_from(pixbuf.rowstride())
        .unwrap_or(u64::MAX)
        .checked_mul(u64::from(height))
        .ok_or(CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: u64::MAX,
            limit: memory_budget.limit(),
        })?;
    reservation.try_resize(
        decoded_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(retained))
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })?,
    )?;
    let mut outputs = Vec::with_capacity(presentations.len());
    for (presentation, &(x, y, width, height)) in presentations.iter_mut().zip(&crops) {
        check_cancelled(Some(cancel))?;
        let crop = pixbuf.new_subpixbuf(
            i32::try_from(x).map_err(|_| CapturePreparationError::PortalGeometry)?,
            i32::try_from(y).map_err(|_| CapturePreparationError::PortalGeometry)?,
            i32::try_from(width).map_err(|_| CapturePreparationError::PortalGeometry)?,
            i32::try_from(height).map_err(|_| CapturePreparationError::PortalGeometry)?,
        );
        let image = pixbuf_to_rgba(&crop, width, height, cancel)?;
        let snapshot = OutputSnapshot::new(
            presentation.output_name.clone(),
            presentation.logical_rect,
            width,
            height,
            OutputTransform::Normal,
            scale_120,
            ColorDescription::Srgb,
        )?;
        presentation.document_rect = Some(presentation.logical_rect);
        outputs.push(CapturedOutput::new(snapshot, image)?);
    }
    drop(pixbuf);
    reservation.try_resize(retained)?;
    check_cancelled(Some(cancel))?;
    Ok(PreparedCapture {
        backend: CaptureBackend::Portal,
        topology_generation: discovery.generation,
        presentation_skew: Duration::ZERO,
        outputs,
        presentations,
        region_targets: Vec::new(),
        region_lookup: None,
        imported_image: None,
        memory_reservation: Some(reservation),
    })
}

type Crop = (u32, u32, u32, u32);

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn crop_layout(
    presentations: &[CapturePresentation],
    width: u32,
    height: u32,
) -> Result<(u32, Vec<Crop>), CapturePreparationError> {
    let first = presentations
        .first()
        .ok_or(CapturePreparationError::NoImportOutput)?;
    let bounds = presentations
        .iter()
        .skip(1)
        .try_fold(first.logical_rect, |bounds, p| {
            Rect::from_min_max(
                Point::new(
                    bounds.min.x.min(p.logical_rect.min.x),
                    bounds.min.y.min(p.logical_rect.min.y),
                ),
                Point::new(
                    bounds.max.x.max(p.logical_rect.max.x),
                    bounds.max.y.max(p.logical_rect.max.y),
                ),
            )
        })?;
    let scale = f64::from(width) / bounds.width();
    let scale_120 = (scale * 120.0).round();
    if width == 0
        || height == 0
        || !scale.is_finite()
        || !(1.0..=f64::from(u32::MAX)).contains(&scale_120)
        || (bounds.height() * scale - f64::from(height)).abs() > 1.0
        || (scale_120 / 120.0 * bounds.width() - f64::from(width)).abs() > 1.0
    {
        return Err(CapturePreparationError::PortalGeometry);
    }
    let crops = presentations
        .iter()
        .map(|p| {
            let x1 = ((p.logical_rect.min.x - bounds.min.x) * scale).round();
            let y1 = ((p.logical_rect.min.y - bounds.min.y) * scale).round();
            let x2 = ((p.logical_rect.max.x - bounds.min.x) * scale).round();
            let y2 = ((p.logical_rect.max.y - bounds.min.y) * scale).round();
            if x1 < 0.0
                || y1 < 0.0
                || x2 > f64::from(width)
                || y2 > f64::from(height)
                || x2 <= x1
                || y2 <= y1
            {
                return Err(CapturePreparationError::PortalGeometry);
            }
            Ok((x1 as u32, y1 as u32, (x2 - x1) as u32, (y2 - y1) as u32))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((scale_120 as u32, crops))
}
