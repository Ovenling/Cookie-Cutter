use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use cookie_cutter_core::{
    Config, EditorDocument, ExportPlan, ExportPlanner, ImageMemoryBudget, ImageMemoryReservation,
};
use cookie_cutter_render::{Image, PngError, ReferenceRenderer, RenderError, encode_png_into};
use thiserror::Error;

#[cfg(test)]
use crate::CapturePresentation;
use crate::PreparedCapture;

/// Canonical immutable payload shared by Copy, Save, and Pin.
#[derive(Debug)]
pub struct FinalizedExport {
    pub plan: ExportPlan,
    pub image: Arc<Image>,
    pub png: Arc<[u8]>,
    plan_memory: Option<ImageMemoryReservation>,
    image_memory: Option<ImageMemoryReservation>,
    png_memory: Option<ImageMemoryReservation>,
}

impl FinalizedExport {
    #[must_use]
    pub fn plan_memory_reservation(&self) -> Option<ImageMemoryReservation> {
        self.plan_memory.clone()
    }

    #[must_use]
    pub fn image_memory_reservation(&self) -> Option<ImageMemoryReservation> {
        self.image_memory.clone()
    }

    #[must_use]
    pub fn png_memory_reservation(&self) -> Option<ImageMemoryReservation> {
        self.png_memory.clone()
    }
}

#[derive(Debug, Error)]
pub enum FinalizeError {
    #[error(transparent)]
    Core(#[from] cookie_cutter_core::CoreError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Png(#[from] PngError),
    #[error("preview rendering failed: {0}")]
    Preview(String),
}

impl From<cookie_cutter_core::MemoryError> for FinalizeError {
    fn from(error: cookie_cutter_core::MemoryError) -> Self {
        Self::Core(error.into())
    }
}

/// Finalizes one snapshot as a combined image or stable groups of overlapping regions.
/// Each payload retains its own budget reservations; failures discard the whole batch
/// before any destination side effects are published.
pub(crate) fn finalize_region_exports(
    document: &EditorDocument,
    separate: bool,
    mut export: impl FnMut(&EditorDocument) -> Result<FinalizedExport, FinalizeError>,
) -> Result<Vec<FinalizedExport>, FinalizeError> {
    if !separate {
        return export(document).map(|image| vec![image]);
    }
    let groups = cookie_cutter_core::capture_region_groups(&document.capture_regions);
    if groups.is_empty() {
        return Err(cookie_cutter_core::CoreError::NoCaptureRegion.into());
    }
    let mut group_document = document.clone();
    groups
        .into_iter()
        .map(|regions| {
            group_document.capture_regions = regions;
            export(&group_document)
        })
        .collect()
}

/// Runs the CPU reference export graph for headless rendering and diagnostics.
/// The egui editor uses `finalize_export_with_preview` instead.
///
/// Strong effects, ordinary effects, annotations, the region-union mask,
/// transparent-RGB zeroing, and deterministic PNG encoding are all completed
/// before any clipboard, filesystem, or pin-specific side effect is attempted.
///
/// # Errors
///
/// Returns a typed error for invalid/empty regions, resource limits, rendering,
/// or PNG encoding. No external side effect occurs in this function.
pub fn finalize_export(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
) -> Result<FinalizedExport, FinalizeError> {
    config.validate()?;
    let outputs = capture
        .outputs
        .iter()
        .map(|output| output.snapshot.clone())
        .collect::<Vec<_>>();
    let plan = ExportPlanner::new(&config.limits).plan(&document.capture_regions, &outputs)?;
    let image = Arc::new(ReferenceRenderer.render(&plan, &capture.outputs, document)?);
    let png = shared_png(&image, None)?;
    Ok(FinalizedExport {
        plan,
        image,
        png,
        plan_memory: None,
        image_memory: None,
        png_memory: None,
    })
}

/// Runs canonical finalization while reserving its checked transient peak from
/// the same budget that already owns the captured pixels and presentation pools.
/// Returned image and PNG leases are split from that peak without double charging.
///
/// # Errors
///
/// Returns a typed planning, shared-budget, rendering, or encoding error.
pub fn finalize_export_budgeted(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
) -> Result<FinalizedExport, FinalizeError> {
    finalize_export_budgeted_inner(
        capture,
        document,
        config,
        memory_budget,
        None,
        0,
        |plan, _| Ok(ReferenceRenderer.render(plan, &capture.outputs, document)?),
    )
}

/// Runs budgeted canonical finalization with cancellation checkpoints
/// throughout reference rendering and deterministic PNG encoding.
#[cfg(test)]
pub(crate) fn finalize_export_budgeted_cancellable(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<FinalizedExport, FinalizeError> {
    finalize_export_budgeted_cancellable_with_padding(
        capture,
        document,
        config,
        memory_budget,
        cancel,
        0,
    )
}

pub(crate) fn finalize_export_budgeted_cancellable_with_padding(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
    padding_pixels: u32,
) -> Result<FinalizedExport, FinalizeError> {
    finalize_export_budgeted_inner(
        capture,
        document,
        config,
        memory_budget,
        Some(cancel),
        padding_pixels,
        |plan, _| {
            Ok(ReferenceRenderer.render_cancellable(plan, &capture.outputs, document, cancel)?)
        },
    )
}

/// Shares planning, masking, encoding and memory ownership with the headless
/// renderer, while egui supplies the actual preview scene pixels.
#[cfg(test)]
pub(crate) fn finalize_export_with_preview(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
    render: impl FnOnce(&ExportPlan, &ImageMemoryReservation) -> Result<Image, FinalizeError>,
) -> Result<FinalizedExport, FinalizeError> {
    finalize_export_with_preview_and_padding(
        capture,
        document,
        config,
        memory_budget,
        cancel,
        0,
        render,
    )
}

pub(crate) fn finalize_export_with_preview_and_padding(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
    padding_pixels: u32,
    render: impl FnOnce(&ExportPlan, &ImageMemoryReservation) -> Result<Image, FinalizeError>,
) -> Result<FinalizedExport, FinalizeError> {
    finalize_export_budgeted_inner(
        capture,
        document,
        config,
        memory_budget,
        Some(cancel),
        padding_pixels,
        render,
    )
}

fn finalize_export_budgeted_inner(
    capture: &PreparedCapture,
    document: &EditorDocument,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: Option<&AtomicBool>,
    padding_pixels: u32,
    render: impl FnOnce(&ExportPlan, &ImageMemoryReservation) -> Result<Image, FinalizeError>,
) -> Result<FinalizedExport, FinalizeError> {
    check_cancel(cancel)?;
    config.validate()?;
    let outputs = capture
        .outputs
        .iter()
        .map(|output| output.snapshot.clone())
        .collect::<Vec<_>>();
    let preflight = ExportPlanner::new(&config.limits).preflight_with_padding(
        &document.capture_regions,
        &outputs,
        padding_pixels,
    )?;
    check_cancel(cancel)?;
    let memory = preflight.memory_estimate();
    let mut transient = memory_budget.try_reserve(memory.additional_peak_image_memory_bytes)?;
    let plan = match cancel {
        Some(cancel) => preflight
            .build_plan_cancellable(cancel)
            .ok_or(RenderError::Cancelled)?,
        None => preflight.build_plan(),
    };
    let mut image = render(&plan, &transient)?;
    if image.width() != plan.width || image.height() != plan.height {
        return Err(FinalizeError::Preview(
            "unexpected image dimensions".to_owned(),
        ));
    }
    // Always apply the planner's region/output union, even when the renderer
    // supplied the complete bounding rectangle. Transparent pixels carry no RGB.
    let row_bytes = plan.width as usize * 4;
    for (y, mask) in plan
        .mask
        .as_bytes()
        .chunks_exact(plan.width as usize)
        .enumerate()
    {
        check_cancel(cancel)?;
        let offset = y * row_bytes;
        let row = &image.as_rgba()[offset..offset + row_bytes];
        // Taking mutable access detaches a sealed frame. Only do that when
        // this row actually contains excluded pixels or hidden RGB to clear.
        if row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(mask)
            .any(|(p, &m)| (m == 0 || p[3] == 0) && *p != [0; 4])
        {
            let row = &mut image.as_rgba_mut()[offset..offset + row_bytes];
            for (pixel, &m) in row.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
                if m == 0 || pixel[3] == 0 {
                    *pixel = [0; 4];
                }
            }
        }
    }
    let image = Arc::new(image);
    check_cancel(cancel)?;
    let png = shared_png(&image, cancel)?;
    check_cancel(cancel)?;

    let plan_bytes = u64::try_from(plan.mask.allocation_bytes()).map_err(|_| {
        cookie_cutter_core::CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: u64::MAX,
            limit: memory_budget.limit(),
        }
    })?;
    let plan_memory = transient.try_split_off(plan_bytes)?;
    let image_bytes = u64::try_from(image.allocation_bytes()).map_err(|_| {
        cookie_cutter_core::CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: u64::MAX,
            limit: memory_budget.limit(),
        }
    })?;
    let image_memory = transient.try_split_off(image_bytes)?;
    let png_bytes =
        u64::try_from(png.len()).map_err(|_| cookie_cutter_core::CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: u64::MAX,
            limit: memory_budget.limit(),
        })?;
    let png_memory = transient.try_split_off(png_bytes)?;
    drop(transient);
    Ok(FinalizedExport {
        plan,
        image,
        png,
        plan_memory: Some(plan_memory),
        image_memory: Some(image_memory),
        png_memory: Some(png_memory),
    })
}

// Encode into the allocation retained by Copy, Save and Pin. Converting a
// finished Vec to Arc<[u8]> would copy the complete PNG into a second buffer.
fn shared_png(image: &Image, cancel: Option<&AtomicBool>) -> Result<Arc<[u8]>, FinalizeError> {
    check_cancel(cancel)?;
    let encoded_bytes = cookie_cutter_core::stored_png_encoded_bytes(image.width(), image.height())
        .map_err(PngError::Core)?;
    let length =
        usize::try_from(encoded_bytes).map_err(|_| PngError::AddressSpace { encoded_bytes })?;
    let mut bytes = bytemuck::allocation::zeroed_arc_slice::<u8>(length);
    encode_png_into(
        image,
        Arc::get_mut(&mut bytes).expect("newly allocated PNG is unique"),
        cancel,
    )?;
    Ok(bytes)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), FinalizeError> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        Err(FinalizeError::Render(RenderError::Cancelled))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::atomic::AtomicBool, time::Duration};

    use cookie_cutter_core::{
        CaptureRegion, ColorDescription, GlobalLogical, OutputSnapshot, OutputTransform, Rect,
    };
    use cookie_cutter_render::{CapturedOutput, encode_png};
    use cookie_cutter_wayland::CaptureBackend;

    use super::*;

    fn capture() -> PreparedCapture {
        let snapshot = OutputSnapshot::new(
            "test",
            Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 4.0, 2.0).unwrap(),
            4,
            2,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let image = Image::from_rgba(
            4,
            2,
            vec![
                1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17,
                18, 255, 19, 20, 21, 255, 22, 23, 24, 255,
            ],
        )
        .unwrap();
        PreparedCapture {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: Duration::ZERO,
            presentations: vec![CapturePresentation {
                output_name: snapshot.stable_id.clone(),
                logical_rect: snapshot.logical_rect,
                document_rect: Some(snapshot.logical_rect),
            }],
            outputs: vec![CapturedOutput::new(snapshot, image).unwrap()],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: None,
            memory_reservation: None,
        }
    }

    #[test]
    fn separate_exports_render_original_groups_before_padding() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        for (x, width) in [(0., 1.5), (1., 1.), (3., 1.)] {
            document
                .add_region(Rect::from_xywh(x, 0., width, 1.).unwrap())
                .unwrap();
        }
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let exports = finalize_region_exports(&document, true, |group| {
            finalize_export_budgeted_cancellable_with_padding(
                &capture(),
                group,
                &config,
                &budget,
                &cancel,
                1,
            )
        })
        .unwrap();
        assert_eq!(exports.len(), 2);
        assert_eq!((exports[0].image.width(), exports[1].image.width()), (3, 2));
        assert_eq!(exports[0].image.pixel(0, 0), Some([1, 2, 3, 255]));
        assert_eq!(exports[1].image.pixel(1, 0), Some([10, 11, 12, 255]));
        assert_eq!(document.capture_regions.len(), 3);
        assert!(budget.in_use() > 0);
        drop(exports);
        assert_eq!(budget.in_use(), 0);
        assert_eq!(
            finalize_region_exports(&document, false, |group| finalize_export(
                &capture(),
                group,
                &config
            ))
            .unwrap()
            .len(),
            1
        );
        let empty = EditorDocument::from_config(&config).unwrap();
        assert!(
            finalize_region_exports(&empty, true, |group| finalize_export(
                &capture(),
                group,
                &config
            ))
            .is_err()
        );
        cancel.store(true, Ordering::Release);
        assert!(
            finalize_region_exports(&document, true, |group| {
                finalize_export_budgeted_cancellable_with_padding(
                    &capture(),
                    group,
                    &config,
                    &budget,
                    &cancel,
                    1,
                )
            })
            .is_err()
        );
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn separate_exports_preserve_annotations_masks_and_release_failed_batches() {
        use cookie_cutter_core::{
            Affine, Local,
            scene::{Rgba, SceneObject, SceneObjectPayload, ShapeStyle},
        };
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        for (x, y, width, height) in [(0., 0., 2., 1.), (1., 0., 1., 2.), (3., 0., 1., 2.)] {
            document
                .add_region(Rect::from_xywh(x, y, width, height).unwrap())
                .unwrap();
        }
        let red = Rgba {
            red: 1.,
            green: 0.,
            blue: 0.,
            alpha: 1.,
        };
        document
            .add_object(
                SceneObject::new(
                    Affine::<Local, GlobalLogical>::new(1., 0., 0., 1., 0., 0.),
                    Rect::from_xywh(0., 0., 4., 2.).unwrap(),
                    SceneObjectPayload::Rectangle(ShapeStyle {
                        shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                        sides: 5.,
                        stroke_color: red,
                        stroke_width: 0.1,
                        fill_color: red,
                        corner_radius: 0.,
                    }),
                )
                .unwrap(),
            )
            .unwrap();
        let exports = finalize_region_exports(&document, true, |group| {
            finalize_export(&capture(), group, &config)
        })
        .unwrap();
        assert_eq!(exports.len(), 2);
        assert_eq!(exports[0].image.pixel(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(exports[0].image.pixel(0, 1), Some([0; 4]));
        assert_eq!(exports[1].image.pixel(0, 1), Some([255, 0, 0, 255]));
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let result = finalize_region_exports(&document, true, |group| {
            let result = finalize_export_budgeted_cancellable_with_padding(
                &capture(),
                group,
                &config,
                &budget,
                &cancel,
                0,
            );
            cancel.store(true, Ordering::Release);
            result
        });
        assert!(matches!(
            result,
            Err(FinalizeError::Render(RenderError::Cancelled))
        ));
        assert_eq!(budget.in_use(), 0);
        let tiny_budget = ImageMemoryBudget::new(1);
        assert!(
            finalize_region_exports(&document, true, |group| finalize_export_budgeted(
                &capture(),
                group,
                &config,
                &tiny_budget
            ))
            .is_err()
        );
        assert_eq!(tiny_budget.in_use(), 0);
    }

    #[test]
    fn all_terminal_actions_can_share_one_deterministic_export() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(1.0, 0.0, 2.0, 2.0).unwrap())
            .unwrap();

        let first = finalize_export(&capture(), &document, &config).unwrap();
        let second = finalize_export(&capture(), &document, &config).unwrap();
        assert_eq!((first.image.width(), first.image.height()), (2, 2));
        assert_eq!(first.image, second.image);
        assert_eq!(first.png, second.png);
        assert_eq!(&first.png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn padded_finalization_reads_neighbouring_captured_pixels() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(1.0, 0.0, 1.0, 1.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let export = finalize_export_budgeted_cancellable_with_padding(
            &capture(),
            &document,
            &config,
            &budget,
            &cancel,
            1,
        )
        .unwrap();

        assert_eq!((export.image.width(), export.image.height()), (3, 2));
        assert_eq!(export.image.pixel(0, 0), Some([1, 2, 3, 255]));
        assert_eq!(export.image.pixel(2, 0), Some([7, 8, 9, 255]));
    }

    #[test]
    fn sealed_preview_detaches_only_for_masked_or_hidden_pixels() {
        let config = Config::default();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        for (gap, hidden) in [(false, false), (true, false), (false, true)] {
            let mut document = EditorDocument::from_config(&config).unwrap();
            if gap {
                for x in [0., 3.] {
                    document
                        .add_region(Rect::from_xywh(x, 0., 1., 1.).unwrap())
                        .unwrap();
                }
            } else {
                document
                    .add_region(Rect::from_xywh(0., 0., 4., 1.).unwrap())
                    .unwrap();
            }
            let mut frame = cookie_cutter_shared_memory::FrameBuilder::new(16).unwrap();
            frame.as_mut_slice().fill(255);
            if hidden {
                frame.as_mut_slice()[7] = 0;
            }
            let export = finalize_export_with_preview(
                &capture(),
                &document,
                &config,
                &budget,
                &AtomicBool::new(false),
                |_, _| Ok(Image::from_shared_rgba(4, 1, frame.finish().unwrap()).unwrap()),
            )
            .unwrap();
            assert_eq!(export.image.shared_frame_fd().is_some(), !gap && !hidden);
            assert_eq!(
                export.image.pixel(1, 0),
                Some(if gap || hidden { [0; 4] } else { [255; 4] })
            );
            assert_eq!(export.png.as_ref(), encode_png(&export.image).unwrap());
            drop(export);
            assert_eq!(budget.in_use(), 0);
        }
    }

    #[test]
    fn missing_region_fails_before_png_or_side_effects() {
        let config = Config::default();
        let document = EditorDocument::from_config(&config).unwrap();
        assert!(matches!(
            finalize_export(&capture(), &document, &config),
            Err(FinalizeError::Core(
                cookie_cutter_core::CoreError::NoCaptureRegion
            ))
        ));
    }

    #[test]
    fn region_model_used_by_planner_is_the_retained_document_state() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .capture_regions
            .push(CaptureRegion::new(Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap()).unwrap());
        let export = finalize_export(&capture(), &document, &config).unwrap();
        assert_eq!((export.plan.width, export.plan.height), (1, 1));
    }

    #[test]
    fn budgeted_finalization_reserves_peak_then_splits_exact_retained_payloads() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(1.0, 0.0, 2.0, 2.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let mut capture = capture();
        let capture_bytes = capture.image_bytes();
        capture.memory_reservation = Some(budget.try_reserve(capture_bytes).unwrap());
        let outputs = capture
            .outputs
            .iter()
            .map(|output| output.snapshot.clone())
            .collect::<Vec<_>>();
        let expected_peak = ExportPlanner::new(&config.limits)
            .preflight(&document.capture_regions, &outputs)
            .unwrap()
            .memory_estimate()
            .estimated_peak_image_memory_bytes;

        let export = finalize_export_budgeted(&capture, &document, &config, &budget).unwrap();
        let plan_bytes = u64::try_from(export.plan.mask.allocation_bytes()).unwrap();
        let image_bytes = u64::try_from(export.image.allocation_bytes()).unwrap();
        let png_bytes = u64::try_from(export.png.len()).unwrap();
        let retained = plan_bytes + image_bytes + png_bytes;
        let plan_lease = export.plan_memory_reservation().expect("plan lease");
        let image_lease = export.image_memory_reservation().expect("image lease");
        let png_lease = export.png_memory_reservation().expect("PNG lease");
        assert_eq!(plan_lease.bytes(), plan_bytes);
        assert_eq!(image_lease.bytes(), image_bytes);
        assert_eq!(png_lease.bytes(), png_bytes);
        assert_eq!(budget.in_use(), capture_bytes + retained);
        assert_eq!(budget.high_water(), expected_peak);
        assert!(budget.owns(&plan_lease));
        assert!(budget.owns(&image_lease));
        assert!(budget.owns(&png_lease));
        drop(plan_lease);
        drop(image_lease);
        drop(png_lease);
        drop(export);
        assert_eq!(budget.in_use(), capture_bytes);
        drop(capture);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn pre_cancelled_budgeted_finalization_allocates_no_export_payload() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(1.0, 0.0, 2.0, 2.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let mut capture = capture();
        capture.memory_reservation = Some(budget.try_reserve(capture.image_bytes()).unwrap());
        let before = budget.in_use();
        let cancel = AtomicBool::new(true);

        assert!(matches!(
            finalize_export_budgeted_cancellable(&capture, &document, &config, &budget, &cancel,),
            Err(FinalizeError::Render(RenderError::Cancelled))
        ));
        assert_eq!(budget.in_use(), before);
    }
    #[test]
    fn preview_pixels_keep_region_gaps_transparent_and_zero_hidden_rgb() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(0.0, 0.0, 1.0, 2.0).unwrap())
            .unwrap();
        document
            .add_region(Rect::from_xywh(3.0, 0.0, 1.0, 2.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let export = finalize_export_with_preview(
            &capture(),
            &document,
            &config,
            &budget,
            &cancel,
            |plan, memory| {
                assert!(memory.bytes() > 0);
                let mut image =
                    Image::from_rgba(plan.width, plan.height, [100, 150, 200, 128].repeat(8))
                        .unwrap();
                image.as_rgba_mut()[..4].copy_from_slice(&[10, 20, 30, 0]);
                Ok(image)
            },
        )
        .unwrap();
        assert_eq!(export.image.pixel(0, 0), Some([0; 4]));
        assert_eq!(export.image.pixel(1, 0), Some([0; 4]));
        assert_eq!(export.image.pixel(2, 1), Some([0; 4]));
        assert_eq!(export.image.pixel(3, 1), Some([100, 150, 200, 128]));
        assert_eq!(export.png.as_ref(), encode_png(&export.image).unwrap());
        drop(export);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn preview_errors_and_wrong_dimensions_do_not_fall_back_to_another_renderer() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(0.0, 0.0, 4.0, 2.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let result = finalize_export_with_preview(
            &capture(),
            &document,
            &config,
            &budget,
            &cancel,
            |_, _| Err(FinalizeError::Preview("renderer unavailable".to_owned())),
        );
        assert!(matches!(result, Err(FinalizeError::Preview(_))));
        let result = finalize_export_with_preview(
            &capture(),
            &document,
            &config,
            &budget,
            &cancel,
            |_, _| Ok(Image::transparent(1, 1).unwrap()),
        );
        assert!(matches!(result, Err(FinalizeError::Preview(_))));
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn cancellation_after_preview_readback_prevents_encoding_and_releases_memory() {
        let config = Config::default();
        let mut document = EditorDocument::from_config(&config).unwrap();
        document
            .add_region(Rect::from_xywh(0.0, 0.0, 4.0, 2.0).unwrap())
            .unwrap();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);
        let result = finalize_export_with_preview(
            &capture(),
            &document,
            &config,
            &budget,
            &cancel,
            |plan, _| {
                cancel.store(true, Ordering::Release);
                Ok(Image::transparent(plan.width, plan.height).unwrap())
            },
        );
        assert!(matches!(
            result,
            Err(FinalizeError::Render(RenderError::Cancelled))
        ));
        assert_eq!(budget.in_use(), 0);
    }
}
