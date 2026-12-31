#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_lossless,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "all conversions are finite and clipped to u32 capture dimensions before pixel indexing"
)]

use std::sync::atomic::{AtomicBool, Ordering};

use cookie_cutter_core::{
    CapturePixels, CaptureRegion, EditorDocument, ExportPlanPreflight, ExportPlanner,
    GlobalLogical, ImageMemoryBudget, ImageMemoryReservation, IntRect, Local, Point, Rect,
    SceneObject,
    config::Config,
    protected_mapping_allocation_bytes,
    scene::{ArrowObject, Rgba, SceneObjectPayload, ShapeStyle, StepObject},
};
use cookie_cutter_render::{
    CapturedOutput, Image, ReferenceRenderer, RenderError, preview_box_blur,
};

use super::{
    EditorRuntimeError, USE_UI_TOOLBAR,
    controller::{ActiveStrokePreview, EditorChrome},
    toolbar::{ToolbarItem, ToolbarLayout, ToolbarVisualState},
};

const SELECT_INSTRUCTION: &[u8] = b"DRAG TO SELECT A REGION";
const FINALIZATION_ERROR: &[u8] = b"ACTION FAILED - PRESS ENTER";
const PAINT_CANCELLATION_TILE_PIXELS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Banner {
    None,
    SelectRegion,
    FinalizationFailed,
}

#[derive(Debug)]
pub(super) enum SurfaceComposeOutcome {
    Completed(Vec<u8>),
    Cancelled,
}

#[derive(Debug)]
pub(super) struct SurfaceComposePreflight {
    preview: Option<PreviewPreflight>,
}

#[derive(Debug)]
struct PreviewPreflight {
    plan: ExportPlanPreflight,
}

impl SurfaceComposePreflight {
    pub(super) fn additional_peak_image_memory_bytes(&self) -> u64 {
        self.preview.as_ref().map_or(0, |preview| {
            preview
                .plan
                .memory_estimate()
                .additional_peak_image_memory_bytes
        })
    }
}

pub(super) fn preflight_surface_compose(
    capture: &CapturedOutput,
    _regions: &[Rect<GlobalLogical>],
    document: &EditorDocument,
    config: &Config,
) -> Result<SurfaceComposePreflight, EditorRuntimeError> {
    if document.scene_objects.is_empty() {
        return Ok(SurfaceComposePreflight { preview: None });
    }
    // Editor presentation is deliberately not clipped to the export-region
    // union. Annotations and effects stay visible across every captured
    // output while capture regions continue to define final export pixels.
    let capture_regions = [
        CaptureRegion::new(capture.snapshot.logical_rect).map_err(|error| {
            EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: format!("could not cover the editor preview output: {error}"),
            }
        })?,
    ];

    let plan = ExportPlanner::new(&config.limits)
        .preflight(&capture_regions, std::slice::from_ref(&capture.snapshot))
        .map_err(|error| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: format!("could not preflight the live annotation preview: {error}"),
        })?;
    Ok(SurfaceComposePreflight {
        preview: Some(PreviewPreflight { plan }),
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the bounded compose entry keeps its capture, UI state, preflight, and cancellation capability explicit"
)]
pub(super) fn compose_preflighted_surface(
    capture: &CapturedOutput,
    dim_amount: f64,
    regions: &[Rect<GlobalLogical>],
    document: &EditorDocument,
    chrome: EditorChrome,
    banner: Banner,
    toolbar_state: ToolbarVisualState,
    preflight: SurfaceComposePreflight,
    cancel: &AtomicBool,
) -> Result<SurfaceComposeOutcome, EditorRuntimeError> {
    if cancellation_requested(cancel) {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }
    let width = capture.image.width();
    let height = capture.image.height();
    let length = usize::try_from(u64::from(width) * u64::from(height) * 4).map_err(|_| {
        EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "surface byte length overflows the address space".to_owned(),
        }
    })?;
    let mut argb = Vec::with_capacity(length);
    let keep = 1.0 - dim_amount;
    let dim_lut: [u8; 256] = std::array::from_fn(|channel| dim_channel(channel as u8, keep));
    let row_bytes =
        usize::try_from(u64::from(width) * 4).map_err(|_| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "surface row byte length overflows the address space".to_owned(),
        })?;
    if !append_dimmed_pixels(
        capture.image.as_rgba(),
        row_bytes,
        &dim_lut,
        &mut argb,
        || cancellation_requested(cancel),
    ) {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }

    let mut pixel_regions = Vec::with_capacity(regions.len());
    for region in regions {
        if cancellation_requested(cancel) {
            return Ok(SurfaceComposeOutcome::Cancelled);
        }
        if let Some(bounds) = region_capture_bounds(capture, *region)? {
            if !restore_region(&mut argb, capture, bounds, cancel) {
                return Ok(SurfaceComposeOutcome::Cancelled);
            }
            pixel_regions.push(bounds);
        }
    }
    if !paint_scene(&mut argb, capture, document, preflight, cancel)? {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }
    for bounds in pixel_regions {
        if !draw_region_border(
            &mut argb,
            width,
            height,
            bounds,
            capture.snapshot.effective_scale(),
            cancel,
        ) {
            return Ok(SurfaceComposeOutcome::Cancelled);
        }
    }
    if !draw_editor_chrome(&mut argb, capture, chrome, cancel)? {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }
    let message: Option<&[u8]> = match banner {
        Banner::None => None,
        Banner::SelectRegion => Some(SELECT_INSTRUCTION),
        Banner::FinalizationFailed => Some(FINALIZATION_ERROR),
    };
    if let Some(message) = message
        && !draw_instruction(
            &mut argb,
            width,
            height,
            capture.snapshot.effective_scale(),
            message,
            cancel,
        )
    {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }
    if !USE_UI_TOOLBAR {
        let toolbar = ToolbarLayout::for_output(capture.snapshot.logical_rect);
        if !draw_toolbar(&mut argb, capture, &toolbar, toolbar_state, cancel)? {
            return Ok(SurfaceComposeOutcome::Cancelled);
        }
    }
    if cancellation_requested(cancel) {
        return Ok(SurfaceComposeOutcome::Cancelled);
    }
    Ok(SurfaceComposeOutcome::Completed(argb))
}

#[cfg(test)]
fn compose_surface(
    capture: &CapturedOutput,
    dim_amount: f64,
    regions: &[Rect<GlobalLogical>],
    document: &EditorDocument,
    config: &Config,
    banner: Banner,
    toolbar_state: ToolbarVisualState,
) -> Result<Vec<u8>, EditorRuntimeError> {
    let preflight = preflight_surface_compose(capture, regions, document, config)?;
    let cancel = AtomicBool::new(false);
    match compose_preflighted_surface(
        capture,
        dim_amount,
        regions,
        document,
        EditorChrome::default(),
        banner,
        toolbar_state,
        preflight,
        &cancel,
    )? {
        SurfaceComposeOutcome::Completed(surface) => Ok(surface),
        SurfaceComposeOutcome::Cancelled => {
            unreachable!("the test-only never-cancelled token cannot cancel composition")
        }
    }
}

fn paint_scene(
    target: &mut [u8],
    capture: &CapturedOutput,
    document: &EditorDocument,
    preflight: SurfaceComposePreflight,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let Some(preview) = preflight.preview else {
        return Ok(!cancellation_requested(cancel));
    };

    if cancellation_requested(cancel) {
        return Ok(false);
    }
    let Some(plan) = preview.plan.build_plan_cancellable(cancel) else {
        return Ok(false);
    };
    let rendered = match ReferenceRenderer.render_cancellable(
        &plan,
        std::slice::from_ref(capture),
        document,
        cancel,
    ) {
        Ok(rendered) => rendered,
        Err(RenderError::Cancelled) => return Ok(false),
        Err(error) => {
            return Err(EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: format!("could not render the live annotation preview: {error}"),
            });
        }
    };

    let width = capture.image.width();
    let scale = plan.export_scale();
    for y in 0..capture.image.height() {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        for x in 0..width {
            if (x as usize).is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS)
                && cancellation_requested(cancel)
            {
                return Ok(false);
            }
            let global = capture
                .snapshot
                .capture_to_global
                .transform_point(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
            let export_x = (global.x * scale).floor() as i64 - plan.bounds_eps.min_x;
            let export_y = (global.y * scale).floor() as i64 - plan.bounds_eps.min_y;
            let (Ok(export_x), Ok(export_y)) = (u32::try_from(export_x), u32::try_from(export_y))
            else {
                continue;
            };
            let Some(rgba) = rendered.pixel(export_x, export_y) else {
                continue;
            };
            if rgba[3] == 0 {
                continue;
            }
            let offset = (y as usize * width as usize + x as usize) * 4;
            if capture.image.as_rgba()[offset..offset + 4] == rgba {
                continue;
            }
            target[offset..offset + 4].copy_from_slice(&argb_bytes(rgba[0], rgba[1], rgba[2]));
        }
    }
    Ok(!cancellation_requested(cancel))
}

fn cancellation_requested(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Acquire)
}

fn append_dimmed_pixels(
    source: &[u8],
    row_bytes: usize,
    dim_lut: &[u8; 256],
    target: &mut Vec<u8>,
    mut is_cancelled: impl FnMut() -> bool,
) -> bool {
    for row in source.chunks_exact(row_bytes) {
        if is_cancelled() {
            return false;
        }
        for (x, rgba) in row.chunks_exact(4).enumerate() {
            if x.is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS) && is_cancelled() {
                return false;
            }
            let red = dim_lut[usize::from(rgba[0])];
            let green = dim_lut[usize::from(rgba[1])];
            let blue = dim_lut[usize::from(rgba[2])];
            target.extend_from_slice(&argb_bytes(red, green, blue));
        }
    }
    !is_cancelled()
}

fn dim_channel(channel: u8, keep: f64) -> u8 {
    let value = (f64::from(channel) * keep).round().clamp(0.0, 255.0);
    value as u8
}

fn argb_bytes(red: u8, green: u8, blue: u8) -> [u8; 4] {
    ((u32::from(0xff_u8) << 24)
        | (u32::from(red) << 16)
        | (u32::from(green) << 8)
        | u32::from(blue))
    .to_ne_bytes()
}

fn region_capture_bounds(
    capture: &CapturedOutput,
    region: Rect<GlobalLogical>,
) -> Result<Option<IntRect<CapturePixels>>, EditorRuntimeError> {
    let Some(clipped) = region.intersection(capture.snapshot.logical_rect) else {
        return Ok(None);
    };
    let global_to_capture = capture
        .snapshot
        .global_to_capture()
        .map_err(EditorRuntimeError::Interaction)?;
    let bounds = global_to_capture.transform_rect_bounds(clipped);
    let width = i64::from(capture.image.width());
    let height = i64::from(capture.image.height());
    let min_x = (bounds.min.x.floor() as i64).clamp(0, width);
    let min_y = (bounds.min.y.floor() as i64).clamp(0, height);
    let max_x = (bounds.max.x.ceil() as i64).clamp(0, width);
    let max_y = (bounds.max.y.ceil() as i64).clamp(0, height);
    if max_x <= min_x || max_y <= min_y {
        return Ok(None);
    }
    IntRect::new(min_x, min_y, max_x, max_y)
        .map(Some)
        .map_err(EditorRuntimeError::Interaction)
}

fn restore_region(
    target: &mut [u8],
    capture: &CapturedOutput,
    bounds: IntRect<CapturePixels>,
    cancel: &AtomicBool,
) -> bool {
    let width = capture.image.width() as usize;
    let source = capture.image.as_rgba();
    for y in bounds.min_y as usize..bounds.max_y as usize {
        if cancellation_requested(cancel) {
            return false;
        }
        for x in bounds.min_x as usize..bounds.max_x as usize {
            if (x - bounds.min_x as usize).is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS)
                && cancellation_requested(cancel)
            {
                return false;
            }
            let offset = (y * width + x) * 4;
            target[offset..offset + 4].copy_from_slice(&argb_bytes(
                source[offset],
                source[offset + 1],
                source[offset + 2],
            ));
        }
    }
    !cancellation_requested(cancel)
}

fn draw_region_border(
    target: &mut [u8],
    width: u32,
    height: u32,
    bounds: IntRect<CapturePixels>,
    scale: f64,
    cancel: &AtomicBool,
) -> bool {
    let thickness = (scale * 2.0).round().clamp(2.0, 12.0) as i64;
    draw_outline(
        target,
        width,
        height,
        bounds,
        thickness,
        argb_bytes(255, 72, 64),
        cancel,
    )
}

fn draw_editor_chrome(
    target: &mut [u8],
    capture: &CapturedOutput,
    chrome: EditorChrome,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    if let Some(marquee) = chrome.object_marquee
        && let Some(bounds) = region_capture_bounds(capture, marquee)?
    {
        let thickness = (capture.snapshot.effective_scale() * 1.5)
            .round()
            .clamp(1.0, 8.0) as i64;
        if !draw_outline(
            target,
            capture.image.width(),
            capture.image.height(),
            bounds,
            thickness,
            argb_bytes(32, 210, 255),
            cancel,
        ) {
            return Ok(false);
        }
    }
    Ok(!cancellation_requested(cancel))
}

#[allow(clippy::too_many_arguments)]
fn draw_outline(
    target: &mut [u8],
    width: u32,
    height: u32,
    bounds: IntRect<CapturePixels>,
    thickness: i64,
    color: [u8; 4],
    cancel: &AtomicBool,
) -> bool {
    fill_rect(
        target,
        width,
        height,
        bounds.min_x,
        bounds.min_y,
        bounds.max_x,
        bounds.min_y + thickness,
        color,
        cancel,
    ) && fill_rect(
        target,
        width,
        height,
        bounds.min_x,
        bounds.max_y - thickness,
        bounds.max_x,
        bounds.max_y,
        color,
        cancel,
    ) && fill_rect(
        target,
        width,
        height,
        bounds.min_x,
        bounds.min_y,
        bounds.min_x + thickness,
        bounds.max_y,
        color,
        cancel,
    ) && fill_rect(
        target,
        width,
        height,
        bounds.max_x - thickness,
        bounds.min_y,
        bounds.max_x,
        bounds.max_y,
        color,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    target: &mut [u8],
    width: u32,
    height: u32,
    min_x: i64,
    min_y: i64,
    max_x: i64,
    max_y: i64,
    color: [u8; 4],
    cancel: &AtomicBool,
) -> bool {
    let width_i64 = i64::from(width);
    let height_i64 = i64::from(height);
    let min_x = min_x.clamp(0, width_i64) as usize;
    let min_y = min_y.clamp(0, height_i64) as usize;
    let max_x = max_x.clamp(0, width_i64) as usize;
    let max_y = max_y.clamp(0, height_i64) as usize;
    let stride_pixels = width as usize;
    for y in min_y..max_y {
        if cancellation_requested(cancel) {
            return false;
        }
        for x in min_x..max_x {
            if (x - min_x).is_multiple_of(PAINT_CANCELLATION_TILE_PIXELS)
                && cancellation_requested(cancel)
            {
                return false;
            }
            let offset = (y * stride_pixels + x) * 4;
            target[offset..offset + 4].copy_from_slice(&color);
        }
    }
    !cancellation_requested(cancel)
}

fn draw_instruction(
    target: &mut [u8],
    width: u32,
    height: u32,
    output_scale: f64,
    message: &[u8],
    cancel: &AtomicBool,
) -> bool {
    let glyph_scale = (output_scale * 2.0).round().clamp(2.0, 6.0) as usize;
    let margin = 10 * glyph_scale;
    let glyph_advance = 6 * glyph_scale;
    let text_width = message.len() * glyph_advance;
    let box_width = text_width.saturating_add(margin * 2).min(width as usize);
    let box_height = (7 * glyph_scale + margin * 2).min(height as usize);
    let origin_x = (width as usize).saturating_sub(box_width) / 2;
    let origin_y = (height as usize).saturating_sub(box_height) / 2;
    if !fill_rect(
        target,
        width,
        height,
        origin_x as i64,
        origin_y as i64,
        (origin_x + box_width) as i64,
        (origin_y + box_height) as i64,
        argb_bytes(18, 18, 22),
        cancel,
    ) {
        return false;
    }

    let text_origin_x = origin_x + margin.min(box_width / 2);
    let text_origin_y = origin_y + margin.min(box_height / 2);
    for (character_index, character) in message.iter().copied().enumerate() {
        if cancellation_requested(cancel) {
            return false;
        }
        let glyph_x = text_origin_x + character_index * glyph_advance;
        for (row_index, bits) in glyph_rows(character).into_iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) == 0 {
                    continue;
                }
                if !fill_rect(
                    target,
                    width,
                    height,
                    (glyph_x + column * glyph_scale) as i64,
                    (text_origin_y + row_index * glyph_scale) as i64,
                    (glyph_x + (column + 1) * glyph_scale) as i64,
                    (text_origin_y + (row_index + 1) * glyph_scale) as i64,
                    argb_bytes(255, 255, 255),
                    cancel,
                ) {
                    return false;
                }
            }
        }
    }
    !cancellation_requested(cancel)
}

fn draw_toolbar(
    target: &mut [u8],
    capture: &CapturedOutput,
    layout: &ToolbarLayout,
    state: ToolbarVisualState,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let shadow = layout
        .panel
        .translated(0.0, 3.0)
        .map_err(EditorRuntimeError::Interaction)?;
    if !fill_logical_rect(target, capture, shadow, argb_bytes(8, 8, 10), cancel)?
        || !fill_logical_rect(
            target,
            capture,
            layout.panel,
            argb_bytes(24, 25, 31),
            cancel,
        )?
    {
        return Ok(false);
    }

    for button in &layout.buttons {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        let is_active = matches!(button.item, ToolbarItem::Tool(tool) if tool == state.active_tool);
        let color = if state.pressed == Some(button.item) && state.hovered == Some(button.item) {
            argb_bytes(173, 45, 50)
        } else if is_active {
            argb_bytes(224, 57, 63)
        } else if state.hovered == Some(button.item) {
            argb_bytes(67, 70, 82)
        } else {
            argb_bytes(43, 45, 55)
        };
        if !fill_logical_rect(target, capture, button.bounds, color, cancel)?
            || !draw_logical_text(
                target,
                capture,
                button.bounds,
                button.item.label(),
                argb_bytes(255, 255, 255),
                cancel,
            )?
        {
            return Ok(false);
        }
    }
    Ok(!cancellation_requested(cancel))
}

pub(super) fn repaint_toolbar(
    target: &mut [u8],
    capture: &CapturedOutput,
    state: ToolbarVisualState,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    if USE_UI_TOOLBAR {
        return Ok(!cancellation_requested(cancel));
    }
    let layout = ToolbarLayout::for_output(capture.snapshot.logical_rect);
    draw_toolbar(target, capture, &layout, state, cancel)
}

pub(super) fn repaint_stroke_segment(
    target: &mut [u8],
    capture: &CapturedOutput,
    preview: ActiveStrokePreview,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let radius = preview.width / 2.0 + 1.0;
    let bounds = Rect::from_xywh(
        preview.from.x.min(preview.to.x) - radius,
        preview.from.y.min(preview.to.y) - radius,
        (preview.from.x - preview.to.x).abs() + 2.0 * radius,
        (preview.from.y - preview.to.y).abs() + 2.0 * radius,
    )
    .map_err(EditorRuntimeError::Interaction)?;
    let Some(pixel_bounds) = region_capture_bounds(capture, bounds)? else {
        return Ok(!cancellation_requested(cancel));
    };
    let width = capture.image.width() as usize;
    for y in pixel_bounds.min_y..pixel_bounds.max_y {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        for x in pixel_bounds.min_x..pixel_bounds.max_x {
            let global = capture
                .snapshot
                .capture_to_global
                .transform_point(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let distance = distance_to_segment(global, preview.from, preview.to);
            let coverage = radial_coverage(distance, preview.width / 2.0, preview.hardness);
            if coverage <= 0.0 {
                continue;
            }
            let offset = (y as usize * width + x as usize) * 4;
            blend_opaque_argb(&mut target[offset..offset + 4], preview.color, coverage);
        }
    }
    Ok(!cancellation_requested(cancel))
}

pub(super) fn repaint_geometry_preview(
    target: &mut [u8],
    capture: &CapturedOutput,
    object: &SceneObject,
    selected_regions: &[Rect<GlobalLogical>],
    dim_amount: f64,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let Some(pixel_bounds) = geometry_preview_pixel_bounds(capture, object)? else {
        return Ok(!cancellation_requested(cancel));
    };
    repaint_geometry_preview_in_bounds(
        target,
        capture,
        object,
        selected_regions,
        dim_amount,
        memory_budget,
        cancel,
        pixel_bounds,
    )
}

pub(super) fn geometry_preview_pixel_bounds(
    capture: &CapturedOutput,
    object: &SceneObject,
) -> Result<Option<IntRect<CapturePixels>>, EditorRuntimeError> {
    let padding = match &object.payload {
        SceneObjectPayload::Rectangle(style) | SceneObjectPayload::Ellipse(style) => {
            style.stroke_width.max(style.corner_radius)
        }
        SceneObjectPayload::Arrow(arrow) => arrow
            .head_size
            .max(arrow.stroke_width)
            .max(arrow.end_stroke_width),
        SceneObjectPayload::Step(_)
        | SceneObjectPayload::Blur { .. }
        | SceneObjectPayload::Pixelate { .. }
        | SceneObjectPayload::StrongBlur { .. }
        | SceneObjectPayload::StrongPixelate { .. } => 0.0,
        _ => return Ok(None),
    };
    let bounds = object.global_bounds();
    let expanded = Rect::from_xywh(
        bounds.min.x - padding,
        bounds.min.y - padding,
        bounds.width() + padding * 2.0,
        bounds.height() + padding * 2.0,
    )
    .map_err(EditorRuntimeError::Interaction)?;
    region_capture_bounds(capture, expanded)
}

pub(super) struct ArrowPreviewBackup {
    rows: Vec<ArrowPreviewBackupRow>,
    canvas_width: usize,
    pixels: Image,
    _memory: ImageMemoryReservation,
}

struct ArrowPreviewBackupRow {
    y: usize,
    min_x: usize,
    max_x: usize,
    backup_offset: usize,
}

pub(super) fn capture_arrow_preview_backup(
    source: &[u8],
    capture: &CapturedOutput,
    object: &SceneObject,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<Option<ArrowPreviewBackup>, EditorRuntimeError> {
    let SceneObjectPayload::Arrow(arrow) = &object.payload else {
        return Ok(None);
    };
    let transform = capture
        .snapshot
        .global_to_capture()
        .map_err(EditorRuntimeError::Interaction)?;
    let mut spans = vec![None; capture.image.height() as usize];
    for polygon in cookie_cutter_core::shapes::arrow_polygons(object, arrow) {
        let points: Vec<_> = polygon
            .iter()
            .map(|p| transform.transform_point(*p))
            .collect();
        for edge in points[1..].windows(2) {
            include_preview_triangle(&mut spans, capture, [points[0], edge[0], edge[1]]);
        }
    }
    build_arrow_preview_backup(source, capture, spans, memory_budget, cancel)
}

pub(super) fn restore_arrow_preview(
    target: &mut [u8],
    backup: &ArrowPreviewBackup,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    restore_arrow_preview_rows(target, backup, cancel)
}

fn restore_arrow_preview_rows(
    target: &mut [u8],
    backup: &ArrowPreviewBackup,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let source = backup.pixels.as_rgba();
    for row in &backup.rows {
        let byte_len = row
            .max_x
            .checked_sub(row.min_x)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "arrow preview".to_owned(),
                reason: "restore row length overflowed".to_owned(),
            })?;
        let target_start = row
            .y
            .checked_mul(backup.canvas_width)
            .and_then(|pixels| pixels.checked_add(row.min_x))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "arrow preview".to_owned(),
                reason: "restore row target offset overflowed".to_owned(),
            })?;
        let backup_start =
            row.backup_offset
                .checked_mul(4)
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: "arrow preview".to_owned(),
                    reason: "restore backup offset overflowed".to_owned(),
                })?;
        let saved = source
            .get(backup_start..backup_start + byte_len)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "arrow preview".to_owned(),
                reason: "restore backup exceeded its protected image".to_owned(),
            })?;
        let destination = target
            .get_mut(target_start..target_start + byte_len)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "arrow preview".to_owned(),
                reason: "restore row exceeded the canvas".to_owned(),
            })?;
        destination.copy_from_slice(saved);
        if cancellation_requested(cancel) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn include_preview_triangle(
    spans: &mut [Option<(usize, usize)>],
    capture: &CapturedOutput,
    points: [Point<CapturePixels>; 3],
) {
    let min_x = points
        .iter()
        .map(|point| point.x)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as i64;
    let min_y = points
        .iter()
        .map(|point| point.y)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as i64;
    let max_x = points
        .iter()
        .map(|point| point.x)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(f64::from(capture.image.width())) as i64;
    let max_y = points
        .iter()
        .map(|point| point.y)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(f64::from(capture.image.height())) as i64;
    let min_x = usize::try_from(min_x).unwrap_or(0);
    let max_x = usize::try_from(max_x).unwrap_or(capture.image.width() as usize);
    for y in min_y..max_y {
        let Ok(y) = usize::try_from(y) else {
            continue;
        };
        include_preview_span(&mut spans[y], min_x, max_x);
    }
}

fn include_preview_span(span: &mut Option<(usize, usize)>, min_x: usize, max_x: usize) {
    *span = Some(match *span {
        Some((current_min, current_max)) => (current_min.min(min_x), current_max.max(max_x)),
        None => (min_x, max_x),
    });
}

fn build_arrow_preview_backup(
    source: &[u8],
    capture: &CapturedOutput,
    spans: Vec<Option<(usize, usize)>>,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<Option<ArrowPreviewBackup>, EditorRuntimeError> {
    if cancellation_requested(cancel) {
        return Ok(None);
    }
    let total_pixels = spans
        .iter()
        .try_fold(0_usize, |total, span| {
            let width = span.map_or(0, |(min_x, max_x)| max_x.saturating_sub(min_x));
            total.checked_add(width)
        })
        .ok_or_else(|| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "arrow preview backup size overflowed".to_owned(),
        })?;
    let total_pixels_u32 =
        u32::try_from(total_pixels).map_err(|error| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: format!("arrow preview backup is too large: {error}"),
        })?;
    let payload_bytes = u64::try_from(total_pixels)
        .ok()
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "arrow preview backup byte size overflowed".to_owned(),
        })?;
    let allocation_bytes = protected_mapping_allocation_bytes(payload_bytes).ok_or_else(|| {
        EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "arrow preview backup mapping size overflowed".to_owned(),
        }
    })?;
    let reservation = memory_budget.try_reserve(allocation_bytes)?;
    let mut pixels = Image::transparent(total_pixels_u32.max(1), 1).map_err(|error| {
        EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: format!("could not allocate arrow preview backup: {error}"),
        }
    })?;
    let canvas_width = capture.image.width() as usize;
    let mut rows = Vec::new();
    let mut backup_offset = 0_usize;
    for (y, span) in spans.into_iter().enumerate() {
        let Some((min_x, max_x)) = span else {
            continue;
        };
        let pixel_len = max_x - min_x;
        let source_start = y
            .checked_mul(canvas_width)
            .and_then(|pixels| pixels.checked_add(min_x))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "arrow preview source offset overflowed".to_owned(),
            })?;
        let byte_len = pixel_len * 4;
        let backup_start = backup_offset * 4;
        pixels.as_rgba_mut()[backup_start..backup_start + byte_len]
            .copy_from_slice(&source[source_start..source_start + byte_len]);
        rows.push(ArrowPreviewBackupRow {
            y,
            min_x,
            max_x,
            backup_offset,
        });
        backup_offset += pixel_len;
    }
    Ok(Some(ArrowPreviewBackup {
        rows,
        canvas_width,
        pixels,
        _memory: reservation,
    }))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the geometry fast path keeps its bounded target, scene, budget, and cancellation inputs explicit"
)]
fn repaint_geometry_preview_in_bounds(
    target: &mut [u8],
    capture: &CapturedOutput,
    object: &SceneObject,
    selected_regions: &[Rect<GlobalLogical>],
    dim_amount: f64,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
    pixel_bounds: IntRect<CapturePixels>,
) -> Result<bool, EditorRuntimeError> {
    if let SceneObjectPayload::Arrow(arrow) = &object.payload {
        return repaint_arrow_preview(
            target,
            capture,
            object,
            arrow,
            selected_regions,
            dim_amount,
            cancel,
        );
    }
    let blur_radius = match &object.payload {
        SceneObjectPayload::Blur { radius } | SceneObjectPayload::StrongBlur { radius, .. } => {
            Some(*radius)
        }
        _ => None,
    };
    let blur = if let Some(radius) = blur_radius {
        let radius = (radius * capture.snapshot.effective_scale())
            .ceil()
            .max(1.0) as u32;
        let target_width =
            u64::try_from(pixel_bounds.max_x - pixel_bounds.min_x).map_err(|_| {
                EditorRuntimeError::Presentation {
                    output: capture.snapshot.stable_id.clone(),
                    reason: "blur preview width was invalid".to_owned(),
                }
            })?;
        let target_height =
            u64::try_from(pixel_bounds.max_y - pixel_bounds.min_y).map_err(|_| {
                EditorRuntimeError::Presentation {
                    output: capture.snapshot.stable_id.clone(),
                    reason: "blur preview height was invalid".to_owned(),
                }
            })?;
        let radius_i64 = i64::from(radius);
        let source_min_x = pixel_bounds.min_x.saturating_sub(radius_i64);
        let source_min_y = pixel_bounds.min_y.saturating_sub(radius_i64);
        let source_max_x = pixel_bounds
            .max_x
            .saturating_add(radius_i64)
            .min(i64::from(capture.image.width()));
        let source_max_y = pixel_bounds
            .max_y
            .saturating_add(radius_i64)
            .min(i64::from(capture.image.height()));
        let source_width = u64::try_from(source_max_x - source_min_x).map_err(|_| {
            EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "blur preview source width was invalid".to_owned(),
            }
        })?;
        let source_height = u64::try_from(source_max_y - source_min_y).map_err(|_| {
            EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "blur preview source height was invalid".to_owned(),
            }
        })?;
        let horizontal_bytes = target_width
            .checked_mul(source_height)
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(protected_mapping_allocation_bytes)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "blur preview horizontal image estimate overflowed".to_owned(),
            })?;
        let result_bytes = target_width
            .checked_mul(target_height)
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(protected_mapping_allocation_bytes)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "blur preview result image estimate overflowed".to_owned(),
            })?;
        let scratch_bytes = source_width
            .checked_add(source_height)
            .and_then(|length| length.checked_add(2))
            .and_then(|length| length.checked_mul(32))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "blur preview scratch estimate overflowed".to_owned(),
            })?;
        let reservation = memory_budget.try_reserve(
            horizontal_bytes
                .checked_add(result_bytes)
                .and_then(|bytes| bytes.checked_add(scratch_bytes))
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: capture.snapshot.stable_id.clone(),
                    reason: "blur preview peak estimate overflowed".to_owned(),
                })?,
        )?;
        let filter = if matches!(object.payload, SceneObjectPayload::Blur { .. }) {
            cookie_cutter_render::preview_blur
        } else {
            preview_box_blur
        };
        let filtered = filter(&capture.image, radius, pixel_bounds, cancel).map_err(|error| {
            EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: format!("could not render exact blur preview: {error}"),
            }
        })?;
        Some((filtered, reservation))
    } else {
        None
    };
    let inverse = object
        .transform
        .inverse()
        .map_err(EditorRuntimeError::Interaction)?;
    let step_geometry = if let SceneObjectPayload::Step(step) = &object.payload {
        Some(cookie_cutter_core::step::StepGeometry::new(
            object.local_bounds,
            step.start,
        ))
    } else {
        None
    };
    let visual_bounds = object.visual_local_bounds();
    let width = capture.image.width() as usize;
    for y in pixel_bounds.min_y..pixel_bounds.max_y {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        for x in pixel_bounds.min_x..pixel_bounds.max_x {
            let global = capture
                .snapshot
                .capture_to_global
                .transform_point(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let local = inverse.transform_point(global);
            if !visual_bounds.contains(local) {
                continue;
            }
            let direct_argb = match &object.payload {
                SceneObjectPayload::Blur { .. } | SceneObjectPayload::StrongBlur { .. } => {
                    blur.as_ref().and_then(|(filtered, _)| {
                        filtered
                            .pixel(
                                u32::try_from(x - pixel_bounds.min_x).ok()?,
                                u32::try_from(y - pixel_bounds.min_y).ok()?,
                            )
                            .map(|rgba| argb_bytes(rgba[0], rgba[1], rgba[2]))
                    })
                }
                SceneObjectPayload::Pixelate {
                    block_size,
                    phase_x,
                    phase_y,
                } => Some(preview_pixelate_argb(
                    capture,
                    object,
                    global,
                    *block_size,
                    *phase_x,
                    *phase_y,
                )?),
                SceneObjectPayload::StrongPixelate { block_size, .. } => Some(
                    preview_pixelate_argb(capture, object, global, *block_size, 0.0, 0.0)?,
                ),
                _ => None,
            }
            .map(|color| {
                if selected_regions
                    .iter()
                    .any(|region| region.contains(global))
                {
                    color
                } else {
                    dim_argb(color, dim_amount)
                }
            });
            let offset = (y as usize * width + x as usize) * 4;
            if let Some(color) = direct_argb {
                target[offset..offset + 4].copy_from_slice(&color);
                continue;
            }
            let color = match &object.payload {
                SceneObjectPayload::Rectangle(style) => {
                    preview_shape_color(object, style, local, false)
                }
                SceneObjectPayload::Ellipse(style) => {
                    preview_shape_color(object, style, local, true)
                }
                SceneObjectPayload::Step(step) => preview_step_color(
                    step,
                    step_geometry.expect("step geometry was prepared"),
                    local,
                ),
                _ => None,
            };
            let Some(color) = color else {
                continue;
            };
            blend_opaque_argb(&mut target[offset..offset + 4], color, 1.0);
        }
    }
    if let SceneObjectPayload::Step(step) = &object.payload {
        let label = step.label.to_string();
        if !draw_logical_text(
            target,
            capture,
            object.transform.transform_rect_bounds(object.local_bounds),
            label.as_bytes(),
            argb_bytes(
                normalized_color_channel(step.text_color.red),
                normalized_color_channel(step.text_color.green),
                normalized_color_channel(step.text_color.blue),
            ),
            cancel,
        )? {
            return Ok(false);
        }
    }
    Ok(!cancellation_requested(cancel))
}

#[allow(
    clippy::too_many_arguments,
    reason = "the arrow fast path keeps its scene, selection, and cancellation inputs explicit"
)]
fn repaint_arrow_preview(
    target: &mut [u8],
    capture: &CapturedOutput,
    object: &SceneObject,
    arrow: &ArrowObject,
    selected_regions: &[Rect<GlobalLogical>],
    dim_amount: f64,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let transform = capture
        .snapshot
        .global_to_capture()
        .map_err(EditorRuntimeError::Interaction)?;
    let polygons = cookie_cutter_core::shapes::arrow_polygons(object, arrow);
    let pixels: Vec<_> = polygons
        .iter()
        .flatten()
        .map(|point| transform.transform_point(*point))
        .collect();
    let min_x = pixels
        .iter()
        .map(|p| p.x)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.) as i64;
    let min_y = pixels
        .iter()
        .map(|p| p.y)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.) as i64;
    let max_x = pixels
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(f64::from(capture.image.width())) as i64;
    let max_y = pixels
        .iter()
        .map(|p| p.y)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(f64::from(capture.image.height())) as i64;
    for y in min_y..max_y {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        for x in min_x..max_x {
            let point = capture
                .snapshot
                .capture_to_global
                .transform_point(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            if polygons
                .iter()
                .any(|polygon| cookie_cutter_core::shapes::contains(polygon, point))
            {
                paint_preview_pixel(
                    target,
                    capture,
                    x,
                    y,
                    cookie_cutter_core::shapes::arrow_color_at(object, arrow, point),
                    selected_regions,
                    dim_amount,
                )?;
            }
        }
    }
    Ok(!cancellation_requested(cancel))
}

fn paint_preview_pixel(
    target: &mut [u8],
    capture: &CapturedOutput,
    x: i64,
    y: i64,
    color: Rgba,
    selected_regions: &[Rect<GlobalLogical>],
    dim_amount: f64,
) -> Result<(), EditorRuntimeError> {
    let global = capture
        .snapshot
        .capture_to_global
        .transform_point(Point::new(x as f64 + 0.5, y as f64 + 0.5));
    let color = if selected_regions
        .iter()
        .any(|region| region.contains(global))
    {
        color
    } else {
        Rgba {
            red: color.red * (1.0 - dim_amount) as f32,
            green: color.green * (1.0 - dim_amount) as f32,
            blue: color.blue * (1.0 - dim_amount) as f32,
            alpha: color.alpha,
        }
    };
    let x = usize::try_from(x).map_err(|error| EditorRuntimeError::Presentation {
        output: capture.snapshot.stable_id.clone(),
        reason: format!("arrow preview x was invalid: {error}"),
    })?;
    let y = usize::try_from(y).map_err(|error| EditorRuntimeError::Presentation {
        output: capture.snapshot.stable_id.clone(),
        reason: format!("arrow preview y was invalid: {error}"),
    })?;
    let offset = y
        .checked_mul(capture.image.width() as usize)
        .and_then(|pixel| pixel.checked_add(x))
        .and_then(|pixel| pixel.checked_mul(4))
        .ok_or_else(|| EditorRuntimeError::Presentation {
            output: capture.snapshot.stable_id.clone(),
            reason: "arrow preview offset overflowed".to_owned(),
        })?;
    let pixel =
        target
            .get_mut(offset..offset + 4)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: "arrow preview exceeded the presentation buffer".to_owned(),
            })?;
    blend_opaque_argb(pixel, color, 1.0);
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "the bounded text fast path keeps its scene, UI, budget, and cancellation inputs explicit"
)]
pub(super) fn repaint_text_preview(
    target: &mut [u8],
    capture: &CapturedOutput,
    document: &EditorDocument,
    object: &SceneObject,
    chrome: EditorChrome,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let Some(bounds) = object
        .global_bounds()
        .intersection(capture.snapshot.logical_rect)
    else {
        return draw_editor_chrome(target, capture, chrome, cancel);
    };
    let capture_region = CaptureRegion::new(bounds).map_err(EditorRuntimeError::Interaction)?;
    let preflight = ExportPlanner::new(&config.limits)
        .preflight(&[capture_region], std::slice::from_ref(&capture.snapshot))
        .map_err(EditorRuntimeError::Interaction)?;
    let preview_memory = memory_budget.try_reserve(
        preflight
            .memory_estimate()
            .additional_peak_image_memory_bytes,
    )?;
    let Some(plan) = preflight.build_plan_cancellable(cancel) else {
        return Ok(false);
    };
    let mut text_document = EditorDocument::from_config(config)?;
    text_document.session_id = document.session_id;
    text_document.scene_objects.push(object.clone());
    let rendered = match ReferenceRenderer.render_cancellable(
        &plan,
        std::slice::from_ref(capture),
        &text_document,
        cancel,
    ) {
        Ok(rendered) => rendered,
        Err(RenderError::Cancelled) => return Ok(false),
        Err(error) => {
            return Err(EditorRuntimeError::Presentation {
                output: capture.snapshot.stable_id.clone(),
                reason: format!("could not render the active text preview: {error}"),
            });
        }
    };
    let Some(pixel_bounds) = region_capture_bounds(capture, bounds)? else {
        return draw_editor_chrome(target, capture, chrome, cancel);
    };
    let width = capture.image.width() as usize;
    let scale = plan.export_scale();
    for y in pixel_bounds.min_y..pixel_bounds.max_y {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        for x in pixel_bounds.min_x..pixel_bounds.max_x {
            let global = capture
                .snapshot
                .capture_to_global
                .transform_point(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let export_x = (global.x * scale).floor() as i64 - plan.bounds_eps.min_x;
            let export_y = (global.y * scale).floor() as i64 - plan.bounds_eps.min_y;
            let (Ok(export_x), Ok(export_y)) = (u32::try_from(export_x), u32::try_from(export_y))
            else {
                continue;
            };
            let Some(rgba) = rendered.pixel(export_x, export_y) else {
                continue;
            };
            let offset = (y as usize * width + x as usize) * 4;
            if rgba[3] == 0 || capture.image.as_rgba()[offset..offset + 4] == rgba {
                continue;
            }
            target[offset..offset + 4].copy_from_slice(&argb_bytes(rgba[0], rgba[1], rgba[2]));
        }
    }
    drop(rendered);
    drop(preview_memory);
    draw_editor_chrome(target, capture, chrome, cancel)
}

fn dim_argb(color: [u8; 4], keep: f64) -> [u8; 4] {
    let packed = u32::from_ne_bytes(color);
    argb_bytes(
        dim_channel(((packed >> 16) & 0xff) as u8, keep),
        dim_channel(((packed >> 8) & 0xff) as u8, keep),
        dim_channel((packed & 0xff) as u8, keep),
    )
}

fn preview_pixelate_argb(
    capture: &CapturedOutput,
    object: &SceneObject,
    global: Point<GlobalLogical>,
    block_size: f64,
    phase_x: f64,
    phase_y: f64,
) -> Result<[u8; 4], EditorRuntimeError> {
    let phase = object
        .transform
        .transform_point(Point::<Local>::new(phase_x, phase_y));
    let block_x = ((global.x - phase.x) / block_size).floor();
    let block_y = ((global.y - phase.y) / block_size).floor();
    let center = Point::new(
        (block_x + 0.5).mul_add(block_size, phase.x),
        (block_y + 0.5).mul_add(block_size, phase.y),
    );
    let capture_point = capture
        .snapshot
        .global_to_capture()
        .map_err(EditorRuntimeError::Interaction)?
        .transform_point(center);
    let x = (capture_point.x.floor() as i64)
        .clamp(0, i64::from(capture.image.width()).saturating_sub(1)) as usize;
    let y = (capture_point.y.floor() as i64)
        .clamp(0, i64::from(capture.image.height()).saturating_sub(1)) as usize;
    let offset = (y * capture.image.width() as usize + x) * 4;
    let source = capture.image.as_rgba();
    Ok(argb_bytes(
        source[offset],
        source[offset + 1],
        source[offset + 2],
    ))
}

fn preview_step_color(
    step: &StepObject,
    geometry: cookie_cutter_core::step::StepGeometry,
    point: Point<Local>,
) -> Option<Rgba> {
    geometry.contains(point).then_some(step.fill_color)
}

fn normalized_color_channel(value: f32) -> u8 {
    (f64::from(value) * 255.0).round().clamp(0.0, 255.0) as u8
}

fn preview_shape_color(
    object: &SceneObject,
    style: &ShapeStyle,
    point: Point<Local>,
    ellipse: bool,
) -> Option<Rgba> {
    if !ellipse && style.shape != cookie_cutter_core::config::ShapeKind::Rectangle {
        let outline =
            cookie_cutter_core::shapes::outline(style.shape, style.sides, object.local_bounds);
        let global = object.transform.transform_point(point);
        let stroke = outline
            .iter()
            .zip(outline.iter().cycle().skip(1))
            .take(outline.len())
            .any(|(a, b)| {
                distance_to_segment(
                    global,
                    object.transform.transform_point(*a),
                    object.transform.transform_point(*b),
                ) <= style.stroke_width / 2.
            });
        return if stroke {
            Some(style.stroke_color)
        } else if cookie_cutter_core::shapes::contains(&outline, point) {
            Some(style.fill_color)
        } else {
            None
        };
    }
    let bounds = object.local_bounds;
    let scale_x = object
        .transform
        .xx
        .hypot(object.transform.yx)
        .max(f64::EPSILON);
    let scale_y = object
        .transform
        .xy
        .hypot(object.transform.yy)
        .max(f64::EPSILON);
    let inside = if ellipse {
        preview_point_in_ellipse(point, bounds)
    } else {
        preview_point_in_rounded_rect(
            point,
            bounds,
            style.corner_radius / scale_x,
            style.corner_radius / scale_y,
        )
    };
    if !inside {
        return None;
    }
    let inset_x = style.stroke_width / scale_x;
    let inset_y = style.stroke_width / scale_y;
    let inner = Rect::from_min_max(
        Point::new(bounds.min.x + inset_x, bounds.min.y + inset_y),
        Point::new(bounds.max.x - inset_x, bounds.max.y - inset_y),
    )
    .ok();
    let in_inner = inner.is_some_and(|inner| {
        if ellipse {
            preview_point_in_ellipse(point, inner)
        } else {
            let inner_radius = (style.corner_radius - style.stroke_width).max(0.0);
            preview_point_in_rounded_rect(
                point,
                inner,
                inner_radius / scale_x,
                inner_radius / scale_y,
            )
        }
    });
    Some(if in_inner {
        style.fill_color
    } else {
        style.stroke_color
    })
}

fn preview_point_in_ellipse(point: Point<Local>, bounds: Rect<Local>) -> bool {
    let radius_x = bounds.width() / 2.0;
    let radius_y = bounds.height() / 2.0;
    if radius_x <= 0.0 || radius_y <= 0.0 {
        return false;
    }
    let center_x = bounds.min.x.midpoint(bounds.max.x);
    let center_y = bounds.min.y.midpoint(bounds.max.y);
    ((point.x - center_x) / radius_x).powi(2) + ((point.y - center_y) / radius_y).powi(2) <= 1.0
}

fn preview_point_in_rounded_rect(
    point: Point<Local>,
    bounds: Rect<Local>,
    radius_x: f64,
    radius_y: f64,
) -> bool {
    if !bounds.contains(point) {
        return false;
    }
    let radius_x = radius_x.max(0.0).min(bounds.width() / 2.0);
    let radius_y = radius_y.max(0.0).min(bounds.height() / 2.0);
    if radius_x <= 0.0 || radius_y <= 0.0 {
        return true;
    }
    let nearest_x = point
        .x
        .clamp(bounds.min.x + radius_x, bounds.max.x - radius_x);
    let nearest_y = point
        .y
        .clamp(bounds.min.y + radius_y, bounds.max.y - radius_y);
    ((point.x - nearest_x) / radius_x).powi(2) + ((point.y - nearest_y) / radius_y).powi(2) <= 1.0
}

fn distance_to_segment(
    point: Point<GlobalLogical>,
    from: Point<GlobalLogical>,
    to: Point<GlobalLogical>,
) -> f64 {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let length_squared = dx.mul_add(dx, dy * dy);
    if length_squared <= f64::EPSILON {
        return (point.x - from.x).hypot(point.y - from.y);
    }
    let t =
        ((point.x - from.x).mul_add(dx, (point.y - from.y) * dy) / length_squared).clamp(0.0, 1.0);
    (point.x - (from.x + t * dx)).hypot(point.y - (from.y + t * dy))
}

fn radial_coverage(distance: f64, radius: f64, hardness: f64) -> f64 {
    if radius <= 0.0 || distance >= radius {
        return 0.0;
    }
    let inner = radius * hardness.clamp(0.0, 1.0);
    if distance <= inner || inner >= radius {
        1.0
    } else {
        ((radius - distance) / (radius - inner)).clamp(0.0, 1.0)
    }
}

fn blend_opaque_argb(target: &mut [u8], color: Rgba, coverage: f64) {
    let packed = u32::from_ne_bytes(target.try_into().expect("one ARGB pixel"));
    let destination_red = f64::from(((packed >> 16) & 0xff) as u8);
    let destination_green = f64::from(((packed >> 8) & 0xff) as u8);
    let destination_blue = f64::from((packed & 0xff) as u8);
    let alpha = (f64::from(color.alpha) * coverage).clamp(0.0, 1.0);
    let blend = |source: f32, destination: f64| {
        (f64::from(source).mul_add(255.0 * alpha, destination * (1.0 - alpha)))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    target.copy_from_slice(&argb_bytes(
        blend(color.red, destination_red),
        blend(color.green, destination_green),
        blend(color.blue, destination_blue),
    ));
}

fn fill_logical_rect(
    target: &mut [u8],
    capture: &CapturedOutput,
    rect: Rect<GlobalLogical>,
    color: [u8; 4],
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    let Some(clipped) = rect.intersection(capture.snapshot.logical_rect) else {
        return Ok(!cancellation_requested(cancel));
    };
    let transform = capture
        .snapshot
        .global_to_capture()
        .map_err(EditorRuntimeError::Interaction)?;
    let bounds = transform.transform_rect_bounds(clipped);
    Ok(fill_rect(
        target,
        capture.image.width(),
        capture.image.height(),
        bounds.min.x.floor() as i64,
        bounds.min.y.floor() as i64,
        bounds.max.x.ceil() as i64,
        bounds.max.y.ceil() as i64,
        color,
        cancel,
    ))
}

fn draw_logical_text(
    target: &mut [u8],
    capture: &CapturedOutput,
    bounds: Rect<GlobalLogical>,
    message: &[u8],
    color: [u8; 4],
    cancel: &AtomicBool,
) -> Result<bool, EditorRuntimeError> {
    const GLYPH_SCALE: f64 = 2.0;
    const GLYPH_ADVANCE: f64 = 6.0 * GLYPH_SCALE;
    let text_width = message.len() as f64 * GLYPH_ADVANCE - GLYPH_SCALE;
    let origin_x = bounds.min.x + (bounds.width() - text_width) / 2.0;
    let origin_y = bounds.min.y + (bounds.height() - 7.0 * GLYPH_SCALE) / 2.0;
    for (character_index, character) in message.iter().copied().enumerate() {
        if cancellation_requested(cancel) {
            return Ok(false);
        }
        let glyph_x = origin_x + character_index as f64 * GLYPH_ADVANCE;
        for (row_index, bits) in glyph_rows(character).into_iter().enumerate() {
            for column in 0..5 {
                if bits & (1 << (4 - column)) == 0 {
                    continue;
                }
                let rect = Rect::from_xywh(
                    glyph_x + column as f64 * GLYPH_SCALE,
                    origin_y + row_index as f64 * GLYPH_SCALE,
                    GLYPH_SCALE,
                    GLYPH_SCALE,
                )
                .map_err(EditorRuntimeError::Interaction)?;
                if !fill_logical_rect(target, capture, rect, color, cancel)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(!cancellation_requested(cancel))
}

fn glyph_rows(character: u8) -> [u8; 7] {
    match character {
        b'0' => [
            0b0_1110, 0b1_0001, 0b1_0011, 0b1_0101, 0b1_1001, 0b1_0001, 0b0_1110,
        ],
        b'1' => [
            0b0_0100, 0b0_1100, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_1110,
        ],
        b'2' => [
            0b0_1110, 0b1_0001, 0b0_0001, 0b0_0010, 0b0_0100, 0b0_1000, 0b1_1111,
        ],
        b'3' => [
            0b1_1110, 0b0_0001, 0b0_0001, 0b0_1110, 0b0_0001, 0b0_0001, 0b1_1110,
        ],
        b'4' => [
            0b0_0010, 0b0_0110, 0b0_1010, 0b1_0010, 0b1_1111, 0b0_0010, 0b0_0010,
        ],
        b'5' => [
            0b1_1111, 0b1_0000, 0b1_0000, 0b1_1110, 0b0_0001, 0b0_0001, 0b1_1110,
        ],
        b'6' => [
            0b0_0110, 0b0_1000, 0b1_0000, 0b1_1110, 0b1_0001, 0b1_0001, 0b0_1110,
        ],
        b'7' => [
            0b1_1111, 0b0_0001, 0b0_0010, 0b0_0100, 0b0_1000, 0b0_1000, 0b0_1000,
        ],
        b'8' => [
            0b0_1110, 0b1_0001, 0b1_0001, 0b0_1110, 0b1_0001, 0b1_0001, 0b0_1110,
        ],
        b'9' => [
            0b0_1110, 0b1_0001, 0b1_0001, 0b0_1111, 0b0_0001, 0b0_0010, 0b0_1100,
        ],
        b'A' => [
            0b0_1110, 0b1_0001, 0b1_0001, 0b1_1111, 0b1_0001, 0b1_0001, 0b1_0001,
        ],
        b'C' => [
            0b0_1111, 0b1_0000, 0b1_0000, 0b1_0000, 0b1_0000, 0b1_0000, 0b0_1111,
        ],
        b'B' => [
            0b1_1110, 0b1_0001, 0b1_0001, 0b1_1110, 0b1_0001, 0b1_0001, 0b1_1110,
        ],
        b'D' => [
            0b1_1110, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_1110,
        ],
        b'E' => [
            0b1_1111, 0b1_0000, 0b1_0000, 0b1_1110, 0b1_0000, 0b1_0000, 0b1_1111,
        ],
        b'F' => [
            0b1_1111, 0b1_0000, 0b1_0000, 0b1_1110, 0b1_0000, 0b1_0000, 0b1_0000,
        ],
        b'G' => [
            0b0_1111, 0b1_0000, 0b1_0000, 0b1_0111, 0b1_0001, 0b1_0001, 0b0_1111,
        ],
        b'I' => [
            0b1_1111, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100, 0b1_1111,
        ],
        b'K' => [
            0b1_0001, 0b1_0010, 0b1_0100, 0b1_1000, 0b1_0100, 0b1_0010, 0b1_0001,
        ],
        b'L' => [
            0b1_0000, 0b1_0000, 0b1_0000, 0b1_0000, 0b1_0000, 0b1_0000, 0b1_1111,
        ],
        b'N' => [
            0b1_0001, 0b1_1001, 0b1_1001, 0b1_0101, 0b1_0011, 0b1_0011, 0b1_0001,
        ],
        b'O' => [
            0b0_1110, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b0_1110,
        ],
        b'P' => [
            0b1_1110, 0b1_0001, 0b1_0001, 0b1_1110, 0b1_0000, 0b1_0000, 0b1_0000,
        ],
        b'R' => [
            0b1_1110, 0b1_0001, 0b1_0001, 0b1_1110, 0b1_0100, 0b1_0010, 0b1_0001,
        ],
        b'S' => [
            0b0_1111, 0b1_0000, 0b1_0000, 0b0_1110, 0b0_0001, 0b0_0001, 0b1_1110,
        ],
        b'T' => [
            0b1_1111, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100,
        ],
        b'U' => [
            0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b0_1110,
        ],
        b'V' => [
            0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b0_1010, 0b0_0100,
        ],
        b'W' => [
            0b1_0001, 0b1_0001, 0b1_0001, 0b1_0001, 0b1_0101, 0b1_0101, 0b0_1010,
        ],
        b'X' => [
            0b1_0001, 0b1_0001, 0b0_1010, 0b0_0100, 0b0_1010, 0b1_0001, 0b1_0001,
        ],
        b'Y' => [
            0b1_0001, 0b1_0001, 0b0_1010, 0b0_0100, 0b0_0100, 0b0_0100, 0b0_0100,
        ],
        b'-' => [0, 0, 0, 0b0_1110, 0, 0, 0],
        b' ' => [0; 7],
        _ => [
            0b1_1111, 0b1_0001, 0b0_0010, 0b0_0100, 0b0_0100, 0, 0b0_0100,
        ],
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use cookie_cutter_core::{
        Affine, ColorDescription, EditorDocument, GlobalLogical, ImageMemoryBudget, IntRect, Local,
        MemoryError, OutputSnapshot, OutputTransform, Point, Rect, SceneObject, ToolKind,
        config::Config,
        scene::{ArrowObject, Rgba, SceneObjectPayload},
    };
    use cookie_cutter_render::{CapturedOutput, Image};

    use super::{
        Banner, SurfaceComposeOutcome, ToolbarItem, ToolbarVisualState, append_dimmed_pixels,
        argb_bytes, capture_arrow_preview_backup, compose_preflighted_surface, compose_surface,
        dim_channel, preflight_surface_compose, region_capture_bounds, repaint_geometry_preview,
        repaint_stroke_segment, restore_arrow_preview,
    };
    use crate::editor::{
        EditorFinalizeAction,
        controller::{ActiveStrokePreview, EditorChrome, EditorController},
        toolbar::ToolbarItem as ControllerToolbarItem,
    };

    const fn toolbar_state() -> ToolbarVisualState {
        ToolbarVisualState {
            hovered: None,
            pressed: None,
            active_tool: ToolKind::Region,
        }
    }

    fn capture() -> CapturedOutput {
        let snapshot = OutputSnapshot::new(
            "DP-1",
            Rect::<GlobalLogical>::from_xywh(10.0, 20.0, 640.0, 480.0).unwrap(),
            640,
            480,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let image = Image::from_rgba(640, 480, [100, 120, 140, 255].repeat(640 * 480)).unwrap();
        CapturedOutput::new(snapshot, image).unwrap()
    }

    #[test]
    fn incremental_stroke_repaint_changes_only_its_bounded_segment() {
        let capture = capture();
        let mut surface = [40, 30, 20, 255].repeat(640 * 480);
        let before = surface.clone();
        let cancel = AtomicBool::new(false);
        assert!(
            repaint_stroke_segment(
                &mut surface,
                &capture,
                ActiveStrokePreview {
                    from: Point::new(100.0, 100.0),
                    to: Point::new(200.0, 100.0),
                    width: 6.0,
                    hardness: 1.0,
                    color: Rgba::RED,
                },
                &cancel,
            )
            .unwrap()
        );
        let stroke_offset = (80 * 640 + 140) * 4;
        assert_ne!(
            &surface[stroke_offset..stroke_offset + 4],
            &before[stroke_offset..stroke_offset + 4]
        );
        let untouched_offset = (300 * 640 + 500) * 4;
        assert_eq!(
            &surface[untouched_offset..untouched_offset + 4],
            &before[untouched_offset..untouched_offset + 4]
        );
    }

    #[test]
    fn cardinal_arrow_preview_keeps_both_head_wings_outside_thin_drag_bounds() {
        let capture = capture();
        let selected = [capture.snapshot.logical_rect];
        let budget = ImageMemoryBudget::new(256 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let cases: [(Point<Local>, [Point<Local>; 2]); 4] = [
            (
                Point::new(100.0, 0.0),
                [Point::new(85.0, 5.0), Point::new(85.0, -5.0)],
            ),
            (
                Point::new(-100.0, 0.0),
                [Point::new(-85.0, 5.0), Point::new(-85.0, -5.0)],
            ),
            (
                Point::new(0.0, 100.0),
                [Point::new(5.0, 85.0), Point::new(-5.0, 85.0)],
            ),
            (
                Point::new(0.0, -100.0),
                [Point::new(5.0, -85.0), Point::new(-5.0, -85.0)],
            ),
        ];

        for (end, wing_samples) in cases {
            let mut min_x = end.x.min(0.0);
            let mut max_x = end.x.max(0.0);
            let mut min_y = end.y.min(0.0);
            let mut max_y = end.y.max(0.0);
            if max_x - min_x < 4.0 {
                min_x -= 2.0;
                max_x += 2.0;
            }
            if max_y - min_y < 4.0 {
                min_y -= 2.0;
                max_y += 2.0;
            }
            let object = SceneObject::new(
                Affine::<Local, GlobalLogical>::new(1.0, 0.0, 0.0, 1.0, 200.0, 200.0),
                Rect::from_min_max(Point::new(min_x, min_y), Point::new(max_x, max_y)).unwrap(),
                SceneObjectPayload::Arrow(ArrowObject {
                    end_color: None,
                    end_head_size: None,
                    end_stroke_width: 3.0,
                    start_head: cookie_cutter_core::config::ArrowHead::None,
                    end_head: cookie_cutter_core::config::ArrowHead::Filled,
                    start: Point::new(0.0, 0.0),
                    end,
                    stroke_color: Rgba::RED,
                    stroke_width: 3.0,
                    head_size: 20.0,
                }),
            )
            .unwrap();
            let mut surface = argb_bytes(0, 0, 0).repeat(640 * 480);
            assert!(
                repaint_geometry_preview(
                    &mut surface,
                    &capture,
                    &object,
                    &selected,
                    0.5,
                    &budget,
                    &cancel,
                )
                .unwrap()
            );
            for sample in wing_samples {
                let global_x = (200.0 + sample.x).floor() as usize;
                let global_y = (200.0 + sample.y).floor() as usize;
                let capture_x = global_x - 10;
                let capture_y = global_y - 20;
                let offset = (capture_y * 640 + capture_x) * 4;
                assert_ne!(
                    &surface[offset..offset + 4],
                    &argb_bytes(0, 0, 0),
                    "arrow head wing for endpoint {end:?} at {sample:?} was clipped"
                );
            }
        }
    }

    #[test]
    fn arrow_preview_restore_returns_every_touched_pixel_to_its_base() {
        let capture = capture();
        let selected = [capture.snapshot.logical_rect];
        let budget = ImageMemoryBudget::new(256 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let object = SceneObject::new(
            Affine::<Local, GlobalLogical>::new(1.0, 0.0, 0.0, 1.0, 115.0, 95.0),
            Rect::from_xywh(0.0, 0.0, 390.0, 277.0).unwrap(),
            SceneObjectPayload::Arrow(ArrowObject {
                end_color: None,
                end_head_size: None,
                end_stroke_width: 7.0,
                start_head: cookie_cutter_core::config::ArrowHead::None,
                end_head: cookie_cutter_core::config::ArrowHead::Filled,
                start: Point::new(0.0, 0.0),
                end: Point::new(390.0, 277.0),
                stroke_color: Rgba::RED,
                stroke_width: 7.0,
                head_size: 29.0,
            }),
        )
        .unwrap();
        let base = argb_bytes(31, 79, 127).repeat(640 * 480);
        let mut surface = base.clone();
        assert!(
            repaint_geometry_preview(
                &mut surface,
                &capture,
                &object,
                &selected,
                0.5,
                &budget,
                &cancel,
            )
            .unwrap()
        );
        assert_ne!(surface, base);
        let backup = capture_arrow_preview_backup(&base, &capture, &object, &budget, &cancel)
            .unwrap()
            .unwrap();
        assert!(restore_arrow_preview(&mut surface, &backup, &cancel).unwrap());
        assert_eq!(surface, base);
    }

    fn empty_document(config: &Config) -> EditorDocument {
        EditorDocument::from_config(config).unwrap()
    }

    fn document_with_brush_stroke(config: &Config) -> (EditorDocument, Vec<Rect<GlobalLogical>>) {
        let mut controller = EditorController::new(config).unwrap();
        controller.pointer_press(Point::new(50.0, 220.0)).unwrap();
        controller
            .pointer_release(Point::new(100.0, 270.0))
            .unwrap();
        let item = ControllerToolbarItem::Tool(ToolKind::Brush);
        controller
            .route_pointer_press(Point::new(0.0, 0.0), Some(item))
            .unwrap();
        controller
            .route_pointer_release(Point::new(0.0, 0.0), Some(item))
            .unwrap();
        controller.pointer_press(Point::new(75.0, 245.0)).unwrap();
        controller.pointer_motion(Point::new(90.0, 260.0)).unwrap();
        controller.pointer_release(Point::new(90.0, 260.0)).unwrap();
        (
            controller.presentation_document(),
            controller.displayed_regions(),
        )
    }

    #[test]
    fn surface_preflight_skips_renderer_memory_when_there_is_no_scene() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let region = Rect::from_xywh(50.0, 220.0, 50.0, 50.0).unwrap();

        let preflight = preflight_surface_compose(&capture, &[region], &document, &config).unwrap();

        assert!(preflight.preview.is_none());
        assert_eq!(preflight.additional_peak_image_memory_bytes(), 0);
    }

    #[test]
    fn surface_preflight_exposes_renderer_peak_before_plan_allocation() {
        let capture = capture();
        let config = Config::default();
        let (document, regions) = document_with_brush_stroke(&config);

        let preflight = preflight_surface_compose(&capture, &regions, &document, &config).unwrap();
        let preview = preflight.preview.as_ref().expect("brush preview plan");
        let memory = preview.plan.memory_estimate();
        assert!(memory.additional_peak_image_memory_bytes > 0);
        assert_eq!(
            preflight.additional_peak_image_memory_bytes(),
            memory.additional_peak_image_memory_bytes
        );
        assert_eq!(
            preview.plan.clone().build_plan().mask.allocation_bytes(),
            usize::try_from(memory.estimated_mask_bytes).unwrap()
        );

        let budget = ImageMemoryBudget::new(memory.additional_peak_image_memory_bytes);
        let resident = budget.try_reserve(1).unwrap();
        let error = budget
            .try_reserve(preflight.additional_peak_image_memory_bytes())
            .unwrap_err();
        assert!(matches!(
            error,
            MemoryError::ResourceLimit {
                resource: "image_memory_bytes",
                ..
            }
        ));
        drop(resident);
        let reservation = budget
            .try_reserve(preflight.additional_peak_image_memory_bytes())
            .unwrap();
        let cancel = AtomicBool::new(false);
        let surface = match compose_preflighted_surface(
            &capture,
            config.capture.dim_amount,
            &regions,
            &document,
            EditorChrome::default(),
            Banner::None,
            toolbar_state(),
            preflight,
            &cancel,
        )
        .unwrap()
        {
            SurfaceComposeOutcome::Completed(surface) => surface,
            SurfaceComposeOutcome::Cancelled => panic!("composition was not cancelled"),
        };
        assert_eq!(surface.len(), capture.image.as_rgba().len());
        assert_eq!(
            reservation.bytes(),
            memory.additional_peak_image_memory_bytes
        );
    }

    #[test]
    fn pre_cancelled_surface_composition_returns_cancelled() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let preflight = preflight_surface_compose(&capture, &[], &document, &config).unwrap();
        let cancel = AtomicBool::new(true);

        let outcome = compose_preflighted_surface(
            &capture,
            config.capture.dim_amount,
            &[],
            &document,
            EditorChrome::default(),
            Banner::None,
            toolbar_state(),
            preflight,
            &cancel,
        )
        .unwrap();

        assert!(matches!(outcome, SurfaceComposeOutcome::Cancelled));
    }

    #[test]
    fn marquee_chrome_changes_preview_without_mutating_export_document() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let document_before = document.render_snapshot();
        let baseline = compose_surface(
            &capture,
            config.capture.dim_amount,
            &[],
            &document,
            &config,
            Banner::None,
            toolbar_state(),
        )
        .unwrap();
        let preflight = preflight_surface_compose(&capture, &[], &document, &config).unwrap();
        let cancel = AtomicBool::new(false);
        let chrome = EditorChrome {
            object_marquee: Some(
                Rect::from_xywh(200.0, 200.0, 80.0, 60.0).expect("marquee bounds"),
            ),
        };
        let with_chrome = match compose_preflighted_surface(
            &capture,
            config.capture.dim_amount,
            &[],
            &document,
            chrome,
            Banner::None,
            toolbar_state(),
            preflight,
            &cancel,
        )
        .unwrap()
        {
            SurfaceComposeOutcome::Completed(surface) => surface,
            SurfaceComposeOutcome::Cancelled => panic!("composition was not cancelled"),
        };

        assert_ne!(with_chrome, baseline);
        assert_eq!(document.capture_regions, document_before.capture_regions);
        assert_eq!(document.scene_objects, document_before.scene_objects);
        assert_eq!(document.history_depth(), document_before.history_depth());
    }

    #[test]
    fn dimming_stops_deterministically_between_rows() {
        let capture = capture();
        let row_bytes = usize::try_from(u64::from(capture.image.width()) * 4).unwrap();
        let dim_lut: [u8; 256] = std::array::from_fn(|channel| dim_channel(channel as u8, 0.5));
        let mut target = Vec::with_capacity(capture.image.as_rgba().len());
        let mut checks = 0_usize;

        let completed = append_dimmed_pixels(
            capture.image.as_rgba(),
            row_bytes,
            &dim_lut,
            &mut target,
            || {
                checks += 1;
                checks >= 4
            },
        );

        assert!(!completed);
        assert_eq!(checks, 4);
        assert_eq!(target.len(), row_bytes);
    }

    #[test]
    fn dimming_is_opaque_and_selected_region_restores_source_color() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let region = Rect::from_xywh(110.0, 270.0, 200.0, 100.0).unwrap();
        let surface = compose_surface(
            &capture,
            0.5,
            &[region],
            &document,
            &config,
            Banner::None,
            toolbar_state(),
        )
        .unwrap();
        assert_eq!(&surface[..4], &argb_bytes(50, 60, 70));

        let selected_offset = (300 * 640 + 150) * 4;
        assert_eq!(
            &surface[selected_offset..selected_offset + 4],
            &argb_bytes(100, 120, 140)
        );
        assert!(surface.chunks_exact(4).all(|pixel| {
            u32::from_ne_bytes(pixel.try_into().expect("four-byte pixel")) >> 24 == 0xff
        }));
    }

    #[test]
    fn instruction_changes_the_center_of_an_empty_selection() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let without = compose_surface(
            &capture,
            0.5,
            &[],
            &document,
            &config,
            Banner::None,
            toolbar_state(),
        )
        .unwrap();
        let with = compose_surface(
            &capture,
            0.5,
            &[],
            &document,
            &config,
            Banner::SelectRegion,
            toolbar_state(),
        )
        .unwrap();
        assert_ne!(with, without);
    }

    #[test]
    fn ui_toolbar_state_does_not_change_canvas_pixels() {
        let capture = capture();
        let config = Config::default();
        let document = empty_document(&config);
        let baseline = compose_surface(
            &capture,
            0.5,
            &[],
            &document,
            &config,
            Banner::None,
            toolbar_state(),
        )
        .unwrap();
        let hovered = compose_surface(
            &capture,
            0.5,
            &[],
            &document,
            &config,
            Banner::None,
            ToolbarVisualState {
                hovered: Some(ToolbarItem::Action(EditorFinalizeAction::Copy)),
                pressed: None,
                active_tool: ToolKind::Pointer,
            },
        )
        .unwrap();
        assert_eq!(baseline, hovered);
    }

    #[test]
    fn transient_and_committed_objects_remain_visible_outside_region_union() {
        let capture = capture();
        let config = Config::default();
        let mut controller = EditorController::new(&config).unwrap();
        controller.pointer_press(Point::new(50.0, 220.0)).unwrap();
        controller
            .pointer_release(Point::new(100.0, 270.0))
            .unwrap();
        let item = ControllerToolbarItem::Tool(ToolKind::Brush);
        controller
            .route_pointer_press(Point::new(0.0, 0.0), Some(item))
            .unwrap();
        controller
            .route_pointer_release(Point::new(0.0, 0.0), Some(item))
            .unwrap();
        controller.pointer_press(Point::new(75.0, 245.0)).unwrap();
        controller.pointer_motion(Point::new(150.0, 320.0)).unwrap();

        let regions = controller.displayed_regions();
        assert_eq!(regions, [Rect::from_xywh(50.0, 220.0, 50.0, 50.0).unwrap()]);
        assert_eq!(
            region_capture_bounds(&capture, regions[0]).unwrap(),
            Some(IntRect::new(40, 200, 90, 250).unwrap())
        );
        let state = controller.toolbar_visual_state();
        let baseline = compose_surface(
            &capture,
            0.5,
            &regions,
            controller.document(),
            &config,
            Banner::None,
            state,
        )
        .unwrap();
        let preview_document = controller.presentation_document();
        let preview = compose_surface(
            &capture,
            0.5,
            &regions,
            &preview_document,
            &config,
            Banner::None,
            state,
        )
        .unwrap();

        let inside_offset = (230 * 640 + 70) * 4;
        assert_ne!(
            &preview[inside_offset..inside_offset + 4],
            &baseline[inside_offset..inside_offset + 4]
        );
        let outside_offset = (280 * 640 + 120) * 4;
        assert_ne!(
            &preview[outside_offset..outside_offset + 4],
            &baseline[outside_offset..outside_offset + 4],
            "preview pixels outside the region union must show the active tool"
        );
        let untouched_outside_offset = (400 * 640 + 500) * 4;
        assert_eq!(
            &preview[untouched_outside_offset..untouched_outside_offset + 4],
            &baseline[untouched_outside_offset..untouched_outside_offset + 4],
            "untouched pixels outside the region union must stay dimmed"
        );

        controller
            .pointer_release(Point::new(150.0, 320.0))
            .unwrap();
        let committed = compose_surface(
            &capture,
            0.5,
            &regions,
            controller.document(),
            &config,
            Banner::None,
            controller.toolbar_visual_state(),
        )
        .unwrap();
        assert_ne!(
            &committed[inside_offset..inside_offset + 4],
            &baseline[inside_offset..inside_offset + 4]
        );
        assert_ne!(
            &committed[outside_offset..outside_offset + 4],
            &baseline[outside_offset..outside_offset + 4],
            "committed pixels outside the region union must remain visible"
        );
    }
}
