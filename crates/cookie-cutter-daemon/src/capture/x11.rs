//! One bounded snapshot per monitor. `RandR`, root capture, and input all use
//! the same root pixel grid, including on rotated and offset outputs.
use super::{
    CaptureBackend, CapturePreparationError as Error, CapturePresentation, CapturedOutput,
    ColorDescription, Config, CoreError, GlobalLogical, Image, ImageMemoryBudget, OutputSnapshot,
    OutputTransform, PreparedCapture, Rect, check_cancelled, prepare_import,
    protected_mapping_allocation_bytes,
};
use ovenling_x11::{Desktop, Rect as XRect};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(crate) fn bounds(r: XRect) -> Result<Rect<GlobalLogical>, CoreError> {
    Rect::from_xywh(
        f64::from(r.x),
        f64::from(r.y),
        f64::from(r.width),
        f64::from(r.height),
    )
}
fn limit(resource: &'static str, required: u64, limit: u64) -> Result<(), Error> {
    if required > limit {
        return Err(CoreError::ResourceLimit {
            resource,
            required,
            limit,
        }
        .into());
    }
    Ok(())
}
/// Prepare a native desktop screenshot or a standalone imported image.
///
/// # Errors
/// Rejects stale layouts, cancellation, invalid image sizes and resource limits.
pub fn prepare_x11(
    path: Option<&Path>,
    config: &Config,
    memory: &ImageMemoryBudget,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<PreparedCapture, Error> {
    check_cancelled(Some(cancel))?;
    let d = Desktop::connect().map_err(|_| Error::X11)?;
    let monitors = d.monitors().map_err(|_| Error::X11)?;
    limit("capture_outputs", monitors.len() as u64, 32)?;
    let presentations = monitors
        .iter()
        .map(|m| {
            let rect = bounds(m.rect)?;
            Ok::<_, Error>(CapturePresentation {
                output_name: m.name.clone(),
                logical_rect: rect,
                document_rect: path.is_none().then_some(rect),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(path) = path {
        return prepare_import(
            CaptureBackend::X11,
            path,
            presentations,
            1,
            config,
            memory,
            cancel,
        );
    }
    let mut count = 0u64;
    let mut bytes = 0u64;
    let mut scratch = 0u64;
    for m in &monitors {
        let r = m.rect;
        limit(
            "image_dimension",
            u64::from(r.width.max(r.height)),
            config.limits.maximum_image_dimension.into(),
        )?;
        let pixels = u64::from(r.width) * u64::from(r.height);
        count = count.saturating_add(pixels);
        limit(
            "capture_pixels",
            count,
            config.limits.maximum_capture_pixels(),
        )?;
        bytes = bytes.saturating_add(
            protected_mapping_allocation_bytes(pixels.saturating_mul(4)).unwrap_or(u64::MAX),
        );
        // The X reply and its decoded strip are short lived. Reserve both
        // before requesting pixels and keep just the protected output frames.
        scratch = scratch.max(u64::from(r.width) * u64::from(r.height.min(256)) * 8);
    }
    let mut reservation = memory.try_reserve(bytes.saturating_add(scratch))?;
    let mut outputs = Vec::with_capacity(monitors.len());
    let start = Instant::now();
    for (monitor, placement) in monitors.iter().zip(&presentations) {
        check_cancelled(Some(cancel))?;
        let r = monitor.rect;
        let size = usize::try_from(u64::from(r.width) * u64::from(r.height) * 4)
            .map_err(|_| Error::X11)?;
        let mut frame =
            cookie_cutter_shared_memory::FrameBuilder::new(size).map_err(Error::SharedFrame)?;
        let cancelled = || cancel.load(Ordering::Acquire) || Instant::now() >= deadline;
        if d.capture_into(
            r,
            config.capture.include_cursor,
            frame.as_mut_slice(),
            cancelled,
        )
        .is_err()
        {
            return Err(if cancelled() {
                Error::Cancelled
            } else {
                Error::X11
            });
        }
        let image = Image::from_shared_rgba_with_opacity(
            r.width,
            r.height,
            frame.finish().map_err(Error::SharedFrame)?,
            true,
        )?;
        let snapshot = OutputSnapshot::new(
            monitor.name.clone(),
            placement.logical_rect,
            r.width,
            r.height,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )?;
        outputs.push(CapturedOutput::new(snapshot, image)?);
    }
    check_cancelled(Some(cancel))?;
    if d.monitors().map_err(|_| Error::X11)? != monitors {
        return Err(Error::NoImportOutput);
    }
    reservation.try_resize(bytes)?;
    let presentation_skew = if monitors.len() > 1 {
        start.elapsed()
    } else {
        Duration::ZERO
    };
    Ok(PreparedCapture {
        backend: CaptureBackend::X11,
        topology_generation: 1,
        presentation_skew,
        outputs,
        presentations,
        region_targets: Vec::new(),
        region_lookup: None,
        imported_image: None,
        memory_reservation: Some(reservation),
    })
}
