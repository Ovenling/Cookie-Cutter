//! Cached annotation tiles. Preview and export use the same scene painting path.
mod blur_cache;
mod eraser;
mod parallel;
#[cfg(test)]
mod performance;
mod pixelation;
mod preview;
mod reuse;
mod sampling;
mod scene;
mod stroke;
pub(crate) use stroke::stroke_tip;

pub use parallel::{BlurTarget, prepare_parallel_blurs};

#[path = "guides.rs"]
mod guides;
#[cfg(test)]
use crate::outline::selection_outline;
use crate::{Result, SourceFrame};
use cookie_cutter_core::selection_geometry::arrow_render_bounds;
use cookie_cutter_core::{
    Affine, GlobalLogical, Local, ObjectId, Point, Rect, SceneObject, TextAlignment, TextWeight,
    scene::{ArrowObject, Rgba, SceneObjectPayload, StepObject, StrokeSample, TextObject},
};
#[cfg(test)]
use egui::Vec2;
use egui::{Color32, Pos2};
pub use guides::{Preview, chrome, mapped_rect, outline_color};
use std::collections::{HashMap, HashSet};

struct Tile {
    object: SceneObject,
    erasers: Vec<SceneObject>,
    scale: f64,
    bounds: Rect<GlobalLogical>,
    texture: egui::TextureHandle,
    patches: Option<egui::Mesh>,
    solid: Option<[u8; 3]>,
    _memory: cookie_cutter_core::ImageMemoryReservation,
}

struct ScreenshotBase {
    objects: Vec<SceneObject>,
    document: Rect<GlobalLogical>,
    scale: f64,
    source_identity: (usize, u32, u32),
    bounds: Rect<GlobalLogical>,
    original: Option<egui::TextureHandle>,
    original_image: Option<cookie_cutter_render::Image>,
    original_memory: Option<cookie_cutter_core::ImageMemoryReservation>,
    blurred: Option<egui::TextureHandle>,
    gpu_texture: Option<egui::TextureId>,
    blur_radius: u32,
    blur_memory: Option<cookie_cutter_core::ImageMemoryReservation>,
    geometry: Option<SpotlightGeometry>,
    opacity: f64,
}
struct SpotlightGeometry {
    objects: Vec<SceneObject>,
    clear: egui::Mesh,
    outside: egui::Mesh,
    _memory: cookie_cutter_core::ImageMemoryReservation,
}

pub struct PreviewGpu<'a> {
    pub gpu: &'a crate::graphics::Graphics,
    pub painter: &'a mut egui_glow::Painter,
    pub capture: egui::TextureId,
}

struct GpuBlur {
    input: egui::TextureId,
    radius: u32,
    texture: egui::TextureId,
    _memory: cookie_cutter_core::ImageMemoryReservation,
}

pub struct Content {
    pub opaque_preview: bool,
    pub(super) native_preview: bool,
    gpu_blur: Option<GpuBlur>,
    stroke: Option<stroke::Stroke>,
    erasing: HashMap<ObjectId, eraser::Preview>,
    pub settle_at: Option<std::time::Instant>,
    tiles: HashMap<ObjectId, Tile>,
    blur_cache: blur_cache::BlurCache,
    prepared_blur: Option<parallel::PreparedBlur>,
    screenshot_base: Option<ScreenshotBase>,
    prepared_scene: Option<scene::Key>,
    pub budget: cookie_cutter_core::ImageMemoryBudget,
}

/// The exact pre-clipping extent used by annotation tiles and canvas invalidation.
pub(super) fn annotation_bounds(object: &SceneObject) -> Rect<GlobalLogical> {
    let margin = match &object.payload {
        SceneObjectPayload::Pencil(s) => s.width,
        SceneObjectPayload::Brush(s) => s.size,
        SceneObjectPayload::Rectangle(s) | SceneObjectPayload::Ellipse(s) => s.stroke_width,
        _ => 8.0,
    };
    if is_effect(object) || matches!(object.payload, SceneObjectPayload::SmartCensor) {
        object.global_bounds()
    } else if let SceneObjectPayload::Arrow(arrow) = &object.payload {
        arrow_render_bounds(object, arrow)
    } else {
        expand_rect(object.global_bounds(), margin.max(2.0))
    }
}

// Erasers are drawn in global coordinates with round caps and joins.
// Include the full feather radius and antialias fringe even for a single dot.
fn eraser_extent(eraser: &SceneObject, scale: f64) -> Option<Rect<GlobalLogical>> {
    let SceneObjectPayload::Eraser { samples, width, .. } = &eraser.payload else {
        return None;
    };
    let mut points = samples
        .iter()
        .map(|sample| eraser.transform.transform_point(sample.position));
    let first = points.next()?;
    let mut bounds = Rect {
        min: first,
        max: first,
    };
    for p in points {
        bounds.min.x = bounds.min.x.min(p.x);
        bounds.min.y = bounds.min.y.min(p.y);
        bounds.max.x = bounds.max.x.max(p.x);
        bounds.max.y = bounds.max.y.max(p.y);
    }
    Some(expand_rect(bounds, width.max(0.5) + 3. / scale))
}

impl Content {
    pub fn new(budget: cookie_cutter_core::ImageMemoryBudget) -> Self {
        Self {
            opaque_preview: false,
            native_preview: false,
            gpu_blur: None,
            stroke: None,
            erasing: HashMap::new(),
            settle_at: None,
            tiles: HashMap::new(),
            blur_cache: blur_cache::BlurCache::default(),
            prepared_blur: None,
            screenshot_base: None,
            prepared_scene: None,
            budget,
        }
    }

    pub fn settle_stroke(&mut self) {
        if self.settle_at.take().is_some() {
            self.prepared_scene = None;
        }
    }

    pub fn clear_gpu_blur(&mut self, painter: &mut egui_glow::Painter) {
        if let Some(blur) = self.gpu_blur.take() {
            painter.free_texture(blur.texture);
            self.prepared_scene = None;
            if let Some(base) = &mut self.screenshot_base {
                base.gpu_texture = None;
            }
        }
    }

    fn sync_gpu_blur(
        &mut self,
        preview: PreviewGpu<'_>,
        source: &SourceFrame,
        radius: u32,
    ) -> Option<egui::TextureId> {
        let PreviewGpu {
            gpu,
            painter,
            capture,
        } = preview;
        let base = self.screenshot_base.as_ref()?;
        // A rebuilt privacy layer always gets a new handle. Changes to the
        // clear area or a Smart Censor annotation do not change this input.
        let input = base
            .original
            .as_ref()
            .map_or(capture, egui::TextureHandle::id);
        if let Some(blur) = &self.gpu_blur
            && blur.input == input
            && blur.radius == radius
        {
            return Some(blur.texture);
        }
        self.clear_gpu_blur(painter);
        if !source.known_opaque || !(1..=96).contains(&radius) || !gpu.supports_blur() {
            return None;
        }
        let base = self.screenshot_base.as_ref()?;
        let image = base.original_image.as_ref();
        let [w, h] = image.map_or([source.width, source.height], |i| [i.width(), i.height()]);
        let bytes = u64::from(w) * u64::from(h) * 4;
        let retained = self.budget.try_reserve(bytes).ok()?;
        let _scratch = self.budget.try_reserve(bytes).ok()?;
        let blurred = if let Some(image) = image {
            // The managed texture may still be queued for upload by egui.
            // Never substitute the raw capture when a privacy layer exists.
            // Texture and optional premultiplied upload buffer.
            let _upload = self.budget.try_reserve(bytes.checked_mul(2)?).ok()?;
            gpu.blur_image(image, radius)?
        } else {
            gpu.blur_texture(painter.texture(capture)?, [w, h], radius)?
        };
        let texture = painter.register_native_texture(blurred);
        self.gpu_blur = Some(GpuBlur {
            input,
            radius,
            texture,
            _memory: retained,
        });
        Some(texture)
    }

    pub fn set_native_preview(&mut self, enabled: bool) {
        if self.native_preview != enabled {
            // Only these tiles can differ from their export representation.
            self.stroke = None;
            self.erasing.clear();
            self.tiles.retain(|_, tile| {
                tile.patches.is_none()
                    && !is_effect(&tile.object)
                    && !matches!(tile.object.payload, SceneObjectPayload::SmartCensor)
            });
            self.prepared_scene = None;
            self.native_preview = enabled;
        }
    }

    /// Repaints of an unchanged capture scene need no tile preparation.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_revision(
        &mut self,
        ctx: &egui::Context,
        objects: &[SceneObject],
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
        revision: u64,
        preview: Option<PreviewGpu<'_>>,
    ) -> Result<()> {
        if self
            .settle_at
            .is_some_and(|t| t <= std::time::Instant::now())
        {
            self.settle_stroke();
        }
        let key = scene::Key::new(revision, source, document, scale);
        if self.prepared_scene.as_ref() == Some(&key) && self.prepared_blur.is_none() {
            return Ok(());
        }
        self.prepare_inner(ctx, objects, source, document, scale, preview)?;
        self.prepared_scene = Some(key);
        Ok(())
    }

    /// Rasterize only changed annotation bounds; screenshots stay on the GPU.
    pub fn prepare(
        &mut self,
        ctx: &egui::Context,
        objects: &[SceneObject],
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
    ) -> Result<()> {
        self.prepare_inner(ctx, objects, source, document, scale, None)
    }

    fn prepare_inner(
        &mut self,
        ctx: &egui::Context,
        objects: &[SceneObject],
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
        preview: Option<PreviewGpu<'_>>,
    ) -> Result<()> {
        // Direct preparation includes export and optional parallel prefetch.
        // It may replace the preview's tiles without changing its revision.
        self.prepared_scene = None;
        // Spotlight rendering has its own flattened-source cache and scratch
        // budget. Ordinary blur pixels must not compete with that path.
        if objects.iter().any(|o| o.visible && is_spotlight(o)) {
            self.blur_cache.clear();
        }
        self.prepare_screenshot_base(ctx, objects, source, document, scale, preview)?;
        if self.blur_cache.begin(objects, source, document, scale) {
            self.tiles.retain(|_, tile| !is_effect(&tile.object));
        }
        let visible: HashSet<_> = objects.iter().filter(|o| o.visible).map(|o| o.id).collect();
        self.tiles.retain(|id, _| visible.contains(id));
        // The topmost stroke cannot have any subsequent erasers. Older
        // strokes go through the normal compositing path, as do exports.
        if self.native_preview
            && let Some(last) = objects.last().filter(|o| o.visible)
            && stroke::Stroke::update(
                &mut self.stroke,
                ctx,
                last,
                source,
                document,
                &self.budget,
                self.settle_at.is_some(),
            )?
        {
            self.tiles.remove(&last.id);
        } else {
            self.stroke = None;
        }
        let active_eraser = objects.last().filter(|o| {
            self.native_preview
                && self.settle_at.is_some()
                && o.visible
                && matches!(o.payload, SceneObjectPayload::Eraser { .. })
        });
        self.erasing
            .retain(|id, _| active_eraser.is_some() && visible.contains(id));
        let all_erasers: Vec<_> = objects
            .iter()
            .filter(|o| o.visible && matches!(o.payload, SceneObjectPayload::Eraser { .. }))
            .map(|o| (o, eraser_extent(o, scale)))
            .collect();
        let mut eraser_cursor = 0;
        for object in objects.iter().filter(|o| o.visible) {
            if matches!(object.payload, SceneObjectPayload::Eraser { .. }) {
                eraser_cursor += 1;
                continue;
            }
            if self.screenshot_base.is_some() && is_effect(object) {
                continue;
            }
            if self
                .stroke
                .as_ref()
                .is_some_and(|s| s.object.id == object.id)
            {
                continue;
            }
            let base_effect = is_effect(object);
            let erasers = if base_effect {
                &[][..]
            } else {
                &all_erasers[eraser_cursor..]
            };
            let relevant = |bounds| {
                erasers.iter().filter_map(move |(eraser, extent)| {
                    extent
                        .is_none_or(|area| area.intersects(bounds))
                        .then_some(*eraser)
                })
            };
            if self.tiles.get(&object.id).is_some_and(|tile| {
                tile.object == *object
                    && tile.scale == scale
                    && tile.erasers.iter().eq(relevant(tile.bounds))
            }) {
                continue;
            }
            let bounds = annotation_bounds(object);
            let Some(bounds) = bounds.intersection(document) else {
                self.tiles.remove(&object.id);
                self.erasing.remove(&object.id);
                continue;
            };
            let mut bounds = align(bounds, scale);
            if self.native_preview && base_effect {
                if let Some(tile) = self.tiles.get_mut(&object.id)
                    && tile.object.payload == object.payload
                    && tile.scale == scale
                    && tile.bounds.width() * tile.bounds.height()
                        <= 2. * bounds.width() * bounds.height()
                    && bounds.intersection(tile.bounds) == Some(bounds)
                {
                    tile.object = object.clone();
                    continue;
                }
                bounds = preview::backing(bounds, document, &self.budget);
            }
            let erasers: Vec<_> = relevant(bounds).cloned().collect();
            if let Some(active) = active_eraser
                && erasers.last().is_some_and(|e| e.id == active.id)
                && self.erase_preview(ctx, object, &erasers, source, document, bounds)?
            {
                self.tiles.remove(&object.id);
                continue;
            }
            self.erasing.remove(&object.id);
            let solid = (self.native_preview
                && erasers.is_empty()
                && matches!(object.payload, SceneObjectPayload::SmartCensor))
            .then(|| background_color(source, document, object.global_bounds()));
            if solid.is_some()
                && let Some(tile) = self.tiles.get_mut(&object.id)
                && tile.solid == solid
            {
                tile.object = object.clone();
                tile.bounds = bounds;
                continue;
            }
            if erasers.is_empty()
                && let Some(tile) = self.tiles.get_mut(&object.id)
                && tile.erasers.is_empty()
                && tile.scale == scale
                && reuse::translated_pixels(&tile.object, object, tile.bounds, bounds, scale)
            {
                tile.object = object.clone();
                tile.bounds = bounds;
                continue;
            }
            self.tiles.remove(&object.id);
            let size = if solid.is_some() {
                [1, 1]
            } else {
                [
                    (bounds.width() * scale).round() as u32,
                    (bounds.height() * scale).round() as u32,
                ]
            };
            let bytes = u64::from(size[0])
                .checked_mul(u64::from(size[1]))
                .and_then(|n| n.checked_mul(4))
                .filter(|n| *n > 0)
                .ok_or("annotation size overflow")?;
            // Charge the retained GPU tile and its queued upload together. Scratch
            // allocations are leased separately and released after rasterization.
            let retained = bytes.checked_mul(2).ok_or("texture memory overflow")?;
            let mut memory = match self.budget.try_reserve(retained) {
                Ok(memory) => memory,
                Err(_) => {
                    // The cache is optional. Evict it before rejecting an edit
                    // which the existing annotation path can still render.
                    self.blur_cache.clear();
                    self.budget.try_reserve(retained)?
                }
            };
            let halo = match object.payload {
                SceneObjectPayload::Blur { radius } => {
                    (radius.min(96.) * scale).ceil().clamp(1., 512.) as u64
                }
                SceneObjectPayload::StrongBlur { radius, .. } => {
                    ((radius * 2.5).clamp(24., 96.) * scale)
                        .ceil()
                        .clamp(1., 512.) as u64
                }
                _ => 0,
            };
            let cached = (halo > 0).then(|| {
                self.blur_cache
                    .pixels(object, source, bounds, size, &self.budget)
            });
            let mut patches = None;
            let pixels = if let Some(Some(pixels)) = cached {
                pixels
            } else {
                let scratch = (u64::from(size[0]) + halo * 2)
                    .checked_mul(u64::from(size[1]) + halo * 2)
                    .and_then(|n| n.checked_mul(16))
                    .ok_or("annotation scratch overflow")?;
                let _scratch = match self.budget.try_reserve(scratch) {
                    Ok(memory) => memory,
                    Err(_) => {
                        self.blur_cache.clear();
                        self.budget.try_reserve(scratch)?
                    }
                };
                if self.native_preview && !base_effect {
                    let mut surface =
                        draw_surface(object, &erasers, source, document, bounds, scale, size)?;
                    let stride = surface.stride() as usize;
                    let bytes = surface.data()?;
                    if let Some((image, mesh)) = preview::pack_shape(
                        object,
                        bounds,
                        erasers.is_empty(),
                        &bytes,
                        stride,
                        size,
                    ) {
                        patches = Some(mesh);
                        image
                    } else {
                        surface_image(&bytes, stride, size)
                    }
                } else {
                    rasterize(object, &erasers, source, document, bounds, scale, size)?
                }
            };
            // The packed texture and geometry replace the conservative lease
            // for a solid rectangle once raster scratch has been released.
            let actual = pixels.pixels.len() as u64 * 8
                + patches
                    .as_ref()
                    .map_or(0, |mesh| mesh.bytes_used() as u64 * 4);
            if actual < retained {
                memory.try_resize(actual)?;
            }
            let texture = ctx.load_texture(
                format!("annotation-{}", object.id),
                pixels,
                if patches.is_some()
                    || matches!(
                        object.payload,
                        SceneObjectPayload::Pixelate { .. }
                            | SceneObjectPayload::StrongPixelate { .. }
                    )
                {
                    egui::TextureOptions::NEAREST
                } else {
                    egui::TextureOptions::LINEAR
                },
            );
            self.tiles.insert(
                object.id,
                Tile {
                    object: object.clone(),
                    erasers,
                    scale,
                    bounds,
                    texture,
                    patches,
                    solid,
                    _memory: memory,
                },
            );
        }
        Ok(())
    }

    fn prepare_screenshot_base(
        &mut self,
        ctx: &egui::Context,
        objects: &[SceneObject],
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
        mut preview: Option<PreviewGpu<'_>>,
    ) -> Result<()> {
        let prepared_blur = self.prepared_blur.take();
        let mut clear_objects = Vec::new();
        let mut opacity = 0_f64;
        let mut radius = 0_f64;
        for object in objects.iter().filter(|o| o.visible) {
            let corner_radius = match object.payload {
                SceneObjectPayload::Highlight {
                    opacity: amount,
                    corner_radius,
                } => {
                    opacity = opacity.max(amount);
                    corner_radius
                }
                SceneObjectPayload::BlurHighlight {
                    radius: amount,
                    corner_radius,
                } => {
                    radius = radius.max(amount);
                    corner_radius
                }
                _ => continue,
            };
            let mut area = object.clone();
            // Coverage depends only on geometry, never on dim strength or blur radius.
            area.payload = SceneObjectPayload::Highlight {
                opacity: 0.,
                corner_radius,
            };
            clear_objects.push(area);
        }
        if clear_objects.is_empty() {
            if let Some(preview) = preview {
                self.clear_gpu_blur(preview.painter);
            }
            self.screenshot_base = None;
            return Ok(());
        }
        if !scale.is_finite() || scale <= 0. || scale * 120. > f64::from(u32::MAX) {
            return Err("invalid screenshot effect scale".into());
        }
        let base_objects: Vec<_> = privacy_objects(objects, document, self.native_preview)
            .cloned()
            .collect();
        let identity = (
            source.pixels.as_ref().as_ptr() as usize,
            source.width,
            source.height,
        );
        if !self.screenshot_base.as_ref().is_some_and(|base| {
            base.objects == base_objects
                && base.document == document
                && base.scale == scale
                && base.source_identity == identity
        }) {
            if let Some(gpu) = &mut preview {
                self.clear_gpu_blur(gpu.painter);
            }
            self.screenshot_base = None;
            self.tiles.retain(|_, tile| !is_effect(&tile.object));
            let mut base = ScreenshotBase {
                objects: base_objects,
                document,
                scale,
                source_identity: identity,
                bounds: document,
                original: None,
                original_image: None,
                original_memory: None,
                blurred: None,
                gpu_texture: None,
                blur_radius: 0,
                blur_memory: None,
                geometry: None,
                opacity,
            };
            if !base.objects.is_empty() {
                // Only privacy-effect edits require flattening a screenshot. Clear
                // area gestures reuse this base, so they cannot uncover a redaction.
                let snapshot = cookie_cutter_core::OutputSnapshot::new(
                    &source.output_name,
                    document,
                    source.width,
                    source.height,
                    cookie_cutter_core::OutputTransform::Normal,
                    (scale * 120.).round().max(1.) as u32,
                    cookie_cutter_core::ColorDescription::Srgb,
                )?;
                let mut editor =
                    cookie_cutter_core::EditorDocument::new(1, 1, usize::MAX, usize::MAX);
                editor.add_region(document)?;
                editor.scene_objects = base.objects.clone();
                let limits = cookie_cutter_core::config::LimitsConfig::default();
                let preflight = cookie_cutter_core::ExportPlanner::new(&limits)
                    .preflight(&editor.capture_regions, std::slice::from_ref(&snapshot))?;
                let estimate = preflight.memory_estimate();
                base.original_memory = Some(
                    self.budget.try_reserve(
                        estimate
                            .estimated_rgba_bytes
                            .checked_mul(3)
                            .ok_or("screenshot texture memory overflow")?,
                    )?,
                );
                let _scratch = self
                    .budget
                    .try_reserve(estimate.additional_peak_image_memory_bytes)?;
                let plan = preflight.build_plan();
                let capture =
                    cookie_cutter_render::CapturedOutput::new(snapshot, shared_image(source)?)?;
                let image = cookie_cutter_render::render_screenshot_base_cancellable(
                    &plan,
                    &[capture],
                    &editor,
                    &std::sync::atomic::AtomicBool::new(false),
                )?;
                base.original = Some(load_screenshot(ctx, "spotlight-base", &image));
                base.original_image = Some(image);
                base.bounds = align(document, plan.export_scale());
            }
            self.screenshot_base = Some(base);
        }
        let base = self.screenshot_base.as_mut().unwrap();
        base.opacity = opacity;
        let radius_pixels = spotlight_blur_radius(
            radius,
            source,
            document,
            scale,
            base.original_image.is_some(),
        )?;
        let texture = preview.and_then(|gpu| self.sync_gpu_blur(gpu, source, radius_pixels));
        let base = self.screenshot_base.as_mut().unwrap();
        base.gpu_texture = texture;
        let radius_pixels = if base.gpu_texture.is_some() {
            0
        } else {
            radius_pixels
        };
        if base.blur_radius != radius_pixels {
            base.blurred = None;
            base.blur_memory = None;
            base.blur_radius = 0;
            if let Some(prepared) = prepared_blur.filter(|p| p.matches(base, radius_pixels)) {
                let (blurred, mut memory) = prepared.into_pixels();
                let retained = u64::from(blurred.width()) * u64::from(blurred.height()) * 8;
                base.blurred = Some(load_screenshot(ctx, "spotlight-blur", &blurred));
                drop(blurred);
                memory.try_resize(retained)?;
                base.blur_memory = Some(memory);
                base.blur_radius = radius_pixels;
            } else if radius_pixels > 0 {
                let shared;
                let image = if let Some(image) = &base.original_image {
                    image
                } else {
                    shared = shared_image(source)?;
                    &shared
                };
                let bytes = u64::from(image.width()) * u64::from(image.height()) * 4;
                let retained = self
                    .budget
                    .try_reserve(bytes.checked_mul(2).ok_or("blur texture memory overflow")?)?;
                let _scratch = self.budget.try_reserve(
                    bytes
                        .checked_mul(2)
                        .and_then(|b| b.checked_add(u64::from(image.width()) * 64))
                        .ok_or("blur scratch memory overflow")?,
                )?;
                let blurred = cookie_cutter_render::blur_highlight_image_cancellable(
                    image,
                    radius_pixels,
                    &std::sync::atomic::AtomicBool::new(false),
                )?;
                base.blurred = Some(load_screenshot(ctx, "spotlight-blur", &blurred));
                base.blur_memory = Some(retained);
                base.blur_radius = radius_pixels;
            }
        }
        if !base
            .geometry
            .as_ref()
            .is_some_and(|g| g.objects == clear_objects)
        {
            base.geometry = None;
            base.geometry = Some(spotlight_geometry(
                clear_objects,
                document,
                base.bounds,
                scale,
                &self.budget,
            )?);
        }
        Ok(())
    }

    fn base_shapes(
        &self,
        source: egui::TextureId,
        objects: &[SceneObject],
        document: Rect<GlobalLogical>,
        target: egui::Rect,
        clip: egui::Rect,
    ) -> Vec<egui::epaint::ClippedShape> {
        let mut shapes = Vec::new();
        if let Some(base) = &self.screenshot_base {
            if let Some(geometry) = &base.geometry {
                let original = base
                    .original
                    .as_ref()
                    .map_or(source, egui::TextureHandle::id);
                for (mesh, texture, tint) in [
                    (&geometry.clear, original, Color32::WHITE),
                    (
                        &geometry.outside,
                        base.gpu_texture
                            .or_else(|| base.blurred.as_ref().map(egui::TextureHandle::id))
                            .unwrap_or(original),
                        Color32::from_gray(((1. - base.opacity) * 255.).round() as u8),
                    ),
                ] {
                    if mesh.is_empty() {
                        continue;
                    }
                    // Native spotlight quads use the same image-to-screen
                    // mapping. Express the spans as scissors on a fixed quad
                    // so movement only invalidates the changed edges.
                    if self.native_preview && base.original.is_none() && mesh.vertices.len() <= 512
                    {
                        for quad in mesh.vertices.chunks_exact(4) {
                            let map = |p: Pos2| target.min + p.to_vec2() * target.size();
                            let area = egui::Rect::from_min_max(map(quad[0].pos), map(quad[3].pos));
                            shapes.push(egui::epaint::ClippedShape {
                                clip_rect: clip.intersect(area),
                                shape: egui::Shape::image(texture, target, unit_uv(), tint),
                            });
                        }
                        continue;
                    }
                    let mut mesh = mesh.clone();
                    mesh.texture_id = texture;
                    for vertex in &mut mesh.vertices {
                        vertex.pos = Pos2::new(
                            target.min.x + vertex.pos.x * target.width(),
                            target.min.y + vertex.pos.y * target.height(),
                        );
                        vertex.color = tint;
                    }
                    shapes.push(egui::epaint::ClippedShape {
                        clip_rect: clip,
                        shape: egui::Shape::mesh(mesh),
                    });
                }
            }
        } else {
            shapes.push(egui::epaint::ClippedShape {
                clip_rect: clip,
                shape: egui::Shape::image(source, target, unit_uv(), Color32::WHITE),
            });
            for object in objects.iter().filter(|o| o.visible && is_effect(o)) {
                if let Some(tile) = self.tiles.get(&object.id) {
                    shapes.push(egui::epaint::ClippedShape {
                        clip_rect: clip.intersect(mapped_rect(
                            object.global_bounds(),
                            document,
                            target,
                        )),
                        shape: egui::Shape::image(
                            tile.texture.id(),
                            mapped_rect(tile.bounds, document, target),
                            unit_uv(),
                            Color32::WHITE,
                        ),
                    });
                }
            }
        }
        shapes
    }

    pub fn shapes(
        &self,
        source: egui::TextureId,
        objects: &[SceneObject],
        document: Rect<GlobalLogical>,
        target: egui::Rect,
        clip: egui::Rect,
        scene: Option<Preview<'_>>,
    ) -> Vec<egui::epaint::ClippedShape> {
        let clip = clip.intersect(target);
        let mut shapes = self.base_shapes(source, objects, document, target, clip);
        if let Some(preview) = scene {
            let scene = preview.scene;
            // Finish the first base before borrowing the list for dimming.
            let dim = (scene.dim_amount.clamp(0.0, 1.0) * 255.0).round() as u8;
            let revealed = if preview.padded_regions.is_empty() {
                &scene.undimmed_regions
            } else {
                preview.padded_regions
            };
            let mut regions = revealed
                .iter()
                .map(|r| clip.intersect(mapped_rect(*r, document, target)))
                .filter(|r| r.is_positive());
            let first = regions.next();
            let mut dim_area = |clip_rect| {
                shapes.push(egui::epaint::ClippedShape {
                    clip_rect,
                    shape: egui::Shape::rect_filled(target, 0., Color32::from_black_alpha(dim)),
                })
            };
            // With an opaque base the second image would completely
            // overwrite the dimming. Scissor the original dim shape instead.
            if self.opaque_preview
                && let Some(reveal) = first
                && regions.clone().next().is_none()
            {
                for band in crate::software::outside(clip, reveal) {
                    dim_area(band);
                }
            } else {
                dim_area(clip);
                for reveal in first.into_iter().chain(regions) {
                    shapes.extend(self.base_shapes(source, objects, document, target, reveal));
                }
            }
        }
        for object in objects.iter().filter(|o| o.visible && !is_effect(o)) {
            if let Some(preview) = self.erasing.get(&object.id) {
                shapes.extend(preview.shapes(document, target, clip));
            } else if let Some(stroke) = self.stroke.as_ref().filter(|s| s.object.id == object.id) {
                shapes.extend(stroke.shapes(document, target, clip));
            } else if let Some(tile) = self.tiles.get(&object.id) {
                let rect = mapped_rect(tile.bounds, document, target);
                // Keep the quad fixed while the sampled color is stable.
                // Only the changed edges of its clip need to be repainted.
                let (rect, clip) = if tile.solid.is_some() {
                    (target, clip.intersect(rect))
                } else {
                    (rect, clip)
                };
                let shape = if let Some(patches) = &tile.patches {
                    let mut mesh = patches.clone();
                    mesh.texture_id = tile.texture.id();
                    mesh.translate(rect.min.round().to_vec2());
                    egui::Shape::mesh(mesh)
                } else {
                    egui::Shape::image(tile.texture.id(), rect, unit_uv(), Color32::WHITE)
                };
                shapes.push(egui::epaint::ClippedShape {
                    clip_rect: clip,
                    shape,
                });
            }
        }
        shapes
    }

    pub fn opaque_base(&self, objects: &[SceneObject]) -> bool {
        // Even on opaque captures a pixelation block that straddles
        // outputs can contain transparent padding. Repaint its backdrop.
        (self.native_preview
            && self
                .screenshot_base
                .as_ref()
                .is_none_or(|base| base.original.is_none()))
            || (self.screenshot_base.is_none()
                && !objects.iter().any(|o| o.visible && is_effect(o)))
    }

    pub fn paint(
        &self,
        painter: &egui::Painter,
        source: egui::TextureId,
        objects: &[SceneObject],
        document: Rect<GlobalLogical>,
        target: egui::Rect,
        scene: Option<Preview<'_>>,
    ) {
        for shape in self.shapes(
            source,
            objects,
            document,
            target,
            painter.clip_rect(),
            scene,
        ) {
            painter.with_clip_rect(shape.clip_rect).add(shape.shape);
        }
    }
}

/// Skip CPU prefetch when the preview can blur the capture or its filtered base.
pub fn gpu_blur_radius(
    objects: &[SceneObject],
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
) -> Option<u32> {
    if !source.known_opaque {
        return None;
    }
    let mut radius = 0_f64;
    for object in objects.iter().filter(|o| o.visible) {
        if let SceneObjectPayload::BlurHighlight { radius: amount, .. } = object.payload {
            radius = radius.max(amount);
        }
    }
    spotlight_blur_radius(radius, source, document, 1., false)
        .ok()
        .filter(|r| (1..=96).contains(r))
}

fn spotlight_blur_radius(
    radius: f64,
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    scale: f64,
    flattened: bool,
) -> Result<u32> {
    let raster_scale = if flattened {
        scale
    } else {
        f64::from(source.width) / document.width()
    };
    let pixels = radius * raster_scale;
    if !pixels.is_finite() || pixels > f64::from(u32::MAX / 2) {
        return Err("blur radius overflow".into());
    }
    Ok(if radius > 0. {
        pixels.ceil().max(1.) as u32
    } else {
        0
    })
}

fn shared_image(source: &SourceFrame) -> Result<cookie_cutter_render::Image> {
    use std::os::fd::AsFd;
    let pixels = cookie_cutter_shared_memory::SharedPixels::from_fd(
        source.pixels.as_fd().try_clone_to_owned()?,
        source.pixels.as_ref().len(),
        source.pixels.as_ref().len(),
    )?;
    Ok(cookie_cutter_render::Image::from_shared_rgba_with_opacity(
        source.width,
        source.height,
        pixels,
        source.known_opaque,
    )?)
}
fn load_screenshot(
    ctx: &egui::Context,
    name: &str,
    image: &cookie_cutter_render::Image,
) -> egui::TextureHandle {
    ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_rgba(),
        ),
        egui::TextureOptions::LINEAR,
    )
}
fn privacy_objects(
    objects: &[SceneObject],
    document: Rect<GlobalLogical>,
    native: bool,
) -> impl Iterator<Item = &SceneObject> {
    // At 1:1 the renderer pads effect bounds by one pixel. Keep the
    // neighboring fringe, including effects that straddle two outputs.
    let padded = expand_rect(document, 1.);
    objects.iter().filter(move |o| {
        o.visible
            && is_effect(o)
            && !is_spotlight(o)
            && (!native || padded.intersection(o.global_bounds()).is_some())
    })
}

fn is_spotlight(object: &SceneObject) -> bool {
    matches!(
        object.payload,
        SceneObjectPayload::Highlight { .. } | SceneObjectPayload::BlurHighlight { .. }
    )
}
fn spotlight_geometry(
    objects: Vec<SceneObject>,
    document: Rect<GlobalLogical>,
    texture_bounds: Rect<GlobalLogical>,
    scale: f64,
    budget: &cookie_cutter_core::ImageMemoryBudget,
) -> Result<SpotlightGeometry> {
    use std::ops::Range;
    type Run = (u32, u32, Vec<Range<u32>>);
    let raster = align(document, scale);
    let width = (raster.width() * scale).round();
    let height = (raster.height() * scale).round();
    if width <= 0. || height <= 0. || width > f64::from(u32::MAX) || height > f64::from(u32::MAX) {
        return Err("spotlight geometry overflow".into());
    }
    let (width, height) = (width as u32, height as u32);
    let row_bytes = (objects.len() as u64)
        .checked_mul(std::mem::size_of::<Range<u32>>() as u64)
        .and_then(|b| b.checked_add(std::mem::size_of::<Run>() as u64))
        .ok_or("spotlight row overflow")?;
    // Reserve before building the bounded scanline metadata and mesh buffers.
    let _scratch = budget.try_reserve(
        row_bytes
            .checked_mul(u64::from(height) + 2)
            .ok_or("spotlight geometry overflow")?,
    )?;
    let mask = cookie_cutter_render::SpotlightMask::new(&objects)?;
    let mut runs: Vec<Run> = Vec::new();
    let mut spans = Vec::new();
    for y in 0..height {
        mask.clear_spans(
            raster.min.y + (f64::from(y) + 0.5) / scale,
            raster.min.x,
            scale,
            width,
            &mut spans,
        );
        if let Some(run) = runs.last_mut().filter(|r| r.2 == spans) {
            run.1 = y + 1;
        } else {
            runs.push((y, y + 1, spans.clone()));
        }
    }
    let mut counts = [0_usize; 2];
    for (_, _, spans) in &runs {
        counts[0] += spans.len();
        let mut start = 0;
        for span in spans {
            if start < span.start {
                counts[1] += 1;
            }
            start = span.end;
        }
        if start < width {
            counts[1] += 1;
        }
    }
    let count = counts[0]
        .checked_add(counts[1])
        .filter(|c| *c <= u32::MAX as usize / 4)
        .ok_or("spotlight mesh overflow")?;
    let bytes = (count as u64)
        .checked_mul(
            (4 * std::mem::size_of::<egui::epaint::Vertex>() + 6 * std::mem::size_of::<u32>())
                as u64,
        )
        .and_then(|b| b.checked_mul(4))
        .ok_or("spotlight mesh overflow")?;
    let memory = budget.try_reserve(bytes)?;
    let mut meshes = [egui::Mesh::default(), egui::Mesh::default()];
    for (mesh, count) in meshes.iter_mut().zip(counts) {
        mesh.vertices.reserve_exact(count * 4);
        mesh.indices.reserve_exact(count * 6);
    }
    let mut quad = |which: usize, start: u32, end: u32, top: u32, bottom: u32| {
        if start == end {
            return;
        }
        let bounds = Rect::from_xywh(
            raster.min.x + f64::from(start) / scale,
            raster.min.y + f64::from(top) / scale,
            f64::from(end - start) / scale,
            f64::from(bottom - top) / scale,
        )
        .expect("nonempty validated spotlight quad");
        let rect = mapped_rect(
            bounds,
            document,
            egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
        );
        let uv = mapped_rect(
            bounds,
            texture_bounds,
            egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
        );
        meshes[which].add_rect_with_uv(rect, uv, Color32::WHITE);
    };
    for (top, bottom, spans) in runs {
        let mut start = 0;
        for span in spans {
            quad(1, start, span.start, top, bottom);
            quad(0, span.start, span.end, top, bottom);
            start = span.end;
        }
        quad(1, start, width, top, bottom);
    }
    let [clear, outside] = meshes;
    Ok(SpotlightGeometry {
        objects,
        clear,
        outside,
        _memory: memory,
    })
}

fn align(rect: Rect<GlobalLogical>, scale: f64) -> Rect<GlobalLogical> {
    Rect {
        min: Point::new(
            (rect.min.x * scale).floor() / scale,
            (rect.min.y * scale).floor() / scale,
        ),
        max: Point::new(
            (rect.max.x * scale).ceil() / scale,
            (rect.max.y * scale).ceil() / scale,
        ),
    }
}
fn unit_uv() -> egui::Rect {
    egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.))
}
fn is_effect(object: &SceneObject) -> bool {
    matches!(
        object.payload,
        SceneObjectPayload::Blur { .. }
            | SceneObjectPayload::StrongBlur { .. }
            | SceneObjectPayload::Pixelate { .. }
            | SceneObjectPayload::StrongPixelate { .. }
            | SceneObjectPayload::Highlight { .. }
            | SceneObjectPayload::BlurHighlight { .. }
    )
}
fn rasterize(
    object: &SceneObject,
    erasers: &[SceneObject],
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    bounds: Rect<GlobalLogical>,
    scale: f64,
    size: [u32; 2],
) -> Result<egui::ColorImage> {
    if is_effect(object) {
        return effect(object, source, document, bounds, scale, size);
    }
    let mut surface = draw_surface(object, erasers, source, document, bounds, scale, size)?;
    let stride = surface.stride() as usize;
    Ok(surface_image(&surface.data()?, stride, size))
}

fn draw_surface(
    object: &SceneObject,
    erasers: &[SceneObject],
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    bounds: Rect<GlobalLogical>,
    scale: f64,
    size: [u32; 2],
) -> Result<cairo::ImageSurface> {
    let surface = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        size[0].try_into()?,
        size[1].try_into()?,
    )?;
    let context = cairo::Context::new(&surface)?;
    context.scale(scale, scale);
    match &object.payload {
        SceneObjectPayload::Pencil(stroke) => draw_polyline(
            &context,
            object,
            &stroke.samples,
            stroke.width,
            stroke.color,
            bounds,
        ),
        SceneObjectPayload::Brush(stroke) => {
            let mask = stroke_mask(
                object,
                &stroke.samples,
                stroke.size,
                stroke.hardness,
                bounds,
                scale,
                size,
            )?;
            context.save()?;
            context.identity_matrix();
            set_source(&context, stroke.color);
            context.mask_surface(&mask, 0., 0.)?;
            context.restore()?;
        }
        SceneObjectPayload::Rectangle(style) | SceneObjectPayload::Ellipse(style) => {
            context.save()?;
            context.transform(cairo_matrix(object.transform, bounds));
            if matches!(object.payload, SceneObjectPayload::Rectangle(_)) {
                if style.shape == cookie_cutter_core::config::ShapeKind::Rectangle {
                    rounded_rectangle_path(&context, object.local_bounds, style.corner_radius);
                } else {
                    let points = cookie_cutter_core::shapes::outline(
                        style.shape,
                        style.sides,
                        object.local_bounds,
                    );
                    context.move_to(points[0].x, points[0].y);
                    for p in &points[1..] {
                        context.line_to(p.x, p.y);
                    }
                    context.close_path();
                }
            } else {
                ellipse_path(&context, object.local_bounds);
            }
            context.restore()?;
            fill_and_stroke(
                &context,
                style.fill_color,
                style.stroke_color,
                style.stroke_width,
            );
        }
        SceneObjectPayload::Arrow(arrow) => draw_arrow(&context, object, arrow, bounds),
        SceneObjectPayload::Step(step) => draw_step(&context, object, step, bounds),
        SceneObjectPayload::Text(text) => draw_text(&context, object, text, bounds),
        SceneObjectPayload::SmartCensor => {
            let color = background_color(source, document, object.global_bounds());
            context.set_source_rgba(
                f64::from(color[0]) / 255.,
                f64::from(color[1]) / 255.,
                f64::from(color[2]) / 255.,
                1.,
            );
            context.paint()?;
        }
        _ => {}
    }
    for eraser in erasers {
        if let SceneObjectPayload::Eraser {
            samples,
            width,
            hardness,
        } = &eraser.payload
        {
            let mask = stroke_mask(eraser, samples, *width, *hardness, bounds, scale, size)?;
            context.save()?;
            context.identity_matrix();
            context.set_operator(cairo::Operator::DestOut);
            context.set_source_rgba(1., 1., 1., 1.);
            context.mask_surface(&mask, 0., 0.)?;
            context.restore()?;
        }
    }
    context.status()?;
    drop(context);
    Ok(surface)
}

fn cairo_color(bgra: &[u8]) -> Color32 {
    // Both Cairo ARGB32 and egui use premultiplied channels.
    let word = u32::from_ne_bytes(bgra.try_into().unwrap());
    Color32::from_rgba_premultiplied(
        (word >> 16) as u8,
        (word >> 8) as u8,
        word as u8,
        (word >> 24) as u8,
    )
}

fn surface_image(bytes: &[u8], stride: usize, size: [u32; 2]) -> egui::ColorImage {
    let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize);
    for row in bytes.chunks_exact(stride) {
        pixels.extend(row[..size[0] as usize * 4].chunks_exact(4).map(cairo_color));
    }
    egui::ColorImage::new([size[0] as usize, size[1] as usize], pixels)
}

fn mask_radius(width: f64, hardness: f64, scale: f64) -> usize {
    (width * (1. - hardness.clamp(0., 1.)) * scale / 4.)
        .ceil()
        .clamp(0., 512.) as usize
}

fn stroke_mask(
    object: &SceneObject,
    samples: &[StrokeSample],
    width: f64,
    hardness: f64,
    bounds: Rect<GlobalLogical>,
    scale: f64,
    size: [u32; 2],
) -> Result<cairo::ImageSurface> {
    let mut mask = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        size[0].try_into()?,
        size[1].try_into()?,
    )?;
    let context = cairo::Context::new(&mask)?;
    context.scale(scale, scale);
    draw_polyline(
        &context,
        object,
        samples,
        width,
        Rgba {
            red: 1.,
            green: 1.,
            blue: 1.,
            alpha: 1.,
        },
        bounds,
    );
    drop(context);
    let radius = mask_radius(width, hardness, scale);
    if radius > 0 {
        let stride = mask.stride() as usize;
        blur_mask(&mut mask.data()?, stride, size, radius);
        mask.mark_dirty();
    }
    Ok(mask)
}

// The brush and eraser mask is premultiplied white. Only its alpha
// contributes, so run the same two truncated box averages on one channel.
fn blur_mask(bytes: &mut [u8], stride: usize, [width, height]: [u32; 2], radius: usize) {
    let (w, h) = (width as usize, height as usize);
    let mut horizontal = vec![0u8; w * h];
    let channel = if cfg!(target_endian = "little") { 3 } else { 0 };
    for (row, out) in bytes
        .chunks_exact(stride)
        .zip(horizontal.chunks_exact_mut(w))
    {
        let alpha = |x: usize| u64::from(row[4 * x + channel]);
        let mut sum = 0;
        let mut hi = 0;
        for (x, dst) in out.iter_mut().enumerate() {
            while hi < (x + radius + 1).min(w) {
                sum += alpha(hi);
                hi += 1;
            }
            if x > radius {
                sum -= alpha(x - radius - 1);
            }
            *dst = ((sum * BLUR_RECIPROCALS[hi - x.saturating_sub(radius)]) >> 32) as u8;
        }
    }
    let mut sums = vec![0u32; w];
    let mut hi = 0;
    for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
        while hi < (y + radius + 1).min(h) {
            for (sum, &a) in sums.iter_mut().zip(&horizontal[hi * w..]) {
                *sum += u32::from(a);
            }
            hi += 1;
        }
        if y > radius {
            for (sum, &a) in sums.iter_mut().zip(&horizontal[(y - radius - 1) * w..]) {
                *sum -= u32::from(a);
            }
        }
        let inverse = BLUR_RECIPROCALS[hi - y.saturating_sub(radius)];
        for (&sum, pixel) in sums.iter().zip(row.chunks_exact_mut(4)) {
            pixel.fill(((u64::from(sum) * inverse) >> 32) as u8);
        }
    }
}

fn sample(source: &SourceFrame, document: Rect<GlobalLogical>, x: f64, y: f64) -> [u8; 4] {
    let x = ((x - document.min.x) / document.width() * f64::from(source.width))
        .floor()
        .clamp(0., f64::from(source.width - 1)) as usize;
    let y = ((y - document.min.y) / document.height() * f64::from(source.height))
        .floor()
        .clamp(0., f64::from(source.height - 1)) as usize;
    source.pixels.as_ref()[(y * source.width as usize + x) * 4..][..4]
        .try_into()
        .unwrap()
}
fn background_color(
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    bounds: Rect<GlobalLogical>,
) -> [u8; 3] {
    let mut bins = [[0_u32; 4]; 4096];
    for i in 0..64 {
        let t = (f64::from(i) + 0.5) / 64.;
        for (x, y) in [
            (bounds.min.x + t * bounds.width(), bounds.min.y - 1.),
            (bounds.min.x + t * bounds.width(), bounds.max.y + 1.),
            (bounds.min.x - 1., bounds.min.y + t * bounds.height()),
            (bounds.max.x + 1., bounds.min.y + t * bounds.height()),
        ] {
            let p = sample(source, document, x, y);
            let bin = (usize::from(p[0] >> 4) << 8)
                | (usize::from(p[1] >> 4) << 4)
                | usize::from(p[2] >> 4);
            for c in 0..3 {
                bins[bin][c] += u32::from(p[c]);
            }
            bins[bin][3] += 1;
        }
    }
    let bin = bins.iter().max_by_key(|bin| bin[3]).unwrap();
    [0, 1, 2].map(|c| (bin[c] / bin[3].max(1)) as u8)
}
fn effect(
    object: &SceneObject,
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    bounds: Rect<GlobalLogical>,
    scale: f64,
    size: [u32; 2],
) -> Result<egui::ColorImage> {
    #[cfg(test)]
    performance::reset();
    let (block, radius, phase_x, phase_y) = match object.payload {
        SceneObjectPayload::Blur { radius } => (0., radius.min(96.), 0., 0.),
        SceneObjectPayload::StrongBlur { radius, .. } => {
            (0., (radius * 2.5).clamp(24., 96.), 0., 0.)
        }
        SceneObjectPayload::Pixelate {
            block_size,
            phase_x,
            phase_y,
        } => (block_size.max(1.), 0., phase_x, phase_y),
        SceneObjectPayload::StrongPixelate { block_size, .. } => (block_size.max(1.), 0., 0., 0.),
        _ => return Err("invalid effect".into()),
    };
    let halo = if radius > 0. {
        (radius * scale).ceil().clamp(1., 512.) as u32
    } else {
        0
    };
    let expanded = [
        size[0]
            .checked_add(halo * 2)
            .ok_or("effect width overflow")?,
        size[1]
            .checked_add(halo * 2)
            .ok_or("effect height overflow")?,
    ];
    let count = u64::from(expanded[0]) * u64::from(expanded[1]);
    // The helper's per-scene budget additionally checks retained tiles.
    if count > 128 * 1024 * 1024 {
        return Err("effect scratch budget exceeded".into());
    }
    let mut pixels = Vec::with_capacity(count as usize);
    #[cfg(test)]
    let mut average_calls = 0_u64;
    #[cfg(test)]
    let mut generated_rows = 0_u32;
    let columns = sampling::columns(
        expanded,
        bounds,
        document,
        source.width,
        scale,
        block,
        phase_x,
    );
    let row_cache = if columns.is_none() {
        pixelation::RowCache::for_effect(expanded, block * scale)
    } else {
        None
    };
    #[cfg(test)]
    let cache_bytes = columns.as_ref().map_or_else(
        || {
            row_cache
                .as_ref()
                .map_or(0, pixelation::RowCache::capacity_bytes)
        },
        |columns| columns.capacity() * size_of::<sampling::Column>(),
    );
    let mut previous_block_row = None;
    if let Some(columns) = columns {
        let sy = f64::from(source.height) / document.height();
        for y in 0..expanded[1] {
            let gy = bounds.min.y + (f64::from(y) - f64::from(halo) + 0.5) / scale;
            let by = ((gy - document.min.y - phase_y) / block).floor() as i64;
            if previous_block_row == Some(by) {
                pixels.extend_from_within(pixels.len() - expanded[0] as usize..);
                continue;
            }
            previous_block_row = Some(by);
            #[cfg(test)]
            {
                generated_rows += 1;
            }
            let rows = sampling::span(
                document.min.y + phase_y + by as f64 * block,
                block,
                document.min.y,
                sy,
                source.height,
            );
            let mut last: Option<(i64, Color32)> = None;
            for column in &columns {
                let color = if let Some((_, color)) = last.filter(|(bx, _)| *bx == column.block) {
                    color
                } else {
                    #[cfg(test)]
                    {
                        average_calls += 1;
                    }
                    let p = average_samples(source, column.samples, rows);
                    let color = Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]);
                    last = Some((column.block, color));
                    color
                };
                pixels.push(color);
            }
        }
    } else if let Some(mut cache) = row_cache {
        for y in 0..expanded[1] {
            let gy = bounds.min.y + (f64::from(y) - f64::from(halo) + 0.5) / scale;
            let by = ((gy - document.min.y - phase_y) / block).floor() as i64;
            // Block colors depend on the exact block keys, not the scanline.
            // Reuse the completed row without deriving floating-point boundaries.
            if previous_block_row == Some(by) {
                pixels.extend_from_within(pixels.len() - expanded[0] as usize..);
                continue;
            }
            previous_block_row = Some(by);
            #[cfg(test)]
            {
                generated_rows += 1;
            }
            cache.begin_scanline();
            for x in 0..expanded[0] {
                let gx = bounds.min.x + (f64::from(x) - f64::from(halo) + 0.5) / scale;
                let bx = ((gx - document.min.x - phase_x) / block).floor() as i64;
                let color = cache.color(bx, by, || {
                    #[cfg(test)]
                    {
                        average_calls += 1;
                    }
                    let p = average_block(
                        source,
                        document,
                        document.min.x + phase_x + bx as f64 * block,
                        document.min.y + phase_y + by as f64 * block,
                        block,
                    );
                    Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3])
                });
                pixels.push(color);
            }
        }
    } else {
        let mut blocks = [None; 128];
        for y in 0..expanded[1] {
            let gy = bounds.min.y + (f64::from(y) - f64::from(halo) + 0.5) / scale;
            let by = if block > 0. {
                ((gy - document.min.y - phase_y) / block).floor() as i64
            } else {
                0
            };
            if block > 0. && previous_block_row == Some(by) {
                pixels.extend_from_within(pixels.len() - expanded[0] as usize..);
                continue;
            }
            previous_block_row = Some(by);
            #[cfg(test)]
            {
                generated_rows += 1;
            }
            for x in 0..expanded[0] {
                let gx = bounds.min.x + (f64::from(x) - f64::from(halo) + 0.5) / scale;
                let p = if block > 0. {
                    let bx = ((gx - document.min.x - phase_x) / block).floor() as i64;
                    let slot = (bx.wrapping_add(by.wrapping_mul(131)) as u64 % 128) as usize;
                    if let Some((cx, cy, color)) =
                        blocks[slot].filter(|(cx, cy, _)| *cx == bx && *cy == by)
                    {
                        let _ = (cx, cy);
                        color
                    } else {
                        #[cfg(test)]
                        {
                            average_calls += 1;
                        }
                        let color = average_block(
                            source,
                            document,
                            document.min.x + phase_x + bx as f64 * block,
                            document.min.y + phase_y + by as f64 * block,
                            block,
                        );
                        blocks[slot] = Some((bx, by, color));
                        color
                    }
                } else {
                    sample(source, document, gx, gy)
                };
                pixels.push(Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]));
            }
        }
    }
    if halo > 0 && matches!(object.payload, SceneObjectPayload::Blur { .. }) {
        let kernel = cookie_cutter_render::BlurKernel::new(halo)?;
        let w = size[0] as usize;
        let h = size[1] as usize;
        let mut rows = vec![Color32::TRANSPARENT; w * expanded[1] as usize];
        for (input, output) in pixels
            .chunks_exact(expanded[0] as usize)
            .zip(rows.chunks_exact_mut(w))
        {
            kernel.line(
                w,
                |i| input[i].to_array(),
                |i, [r, g, b, a]| output[i] = Color32::from_rgba_premultiplied(r, g, b, a),
            );
        }
        // Reuse the expanded input for the final compact tile.
        for x in 0..w {
            kernel.line(
                h,
                |i| rows[i * w + x].to_array(),
                |i, [r, g, b, a]| pixels[i * w + x] = Color32::from_rgba_premultiplied(r, g, b, a),
            );
        }
        pixels.truncate(w * h);
        return Ok(egui::ColorImage::new([w, h], pixels));
    }
    if halo > 0 {
        blur(&mut pixels, expanded, halo as usize);
    }
    #[cfg(test)]
    performance::record(
        pixels.as_ptr() as usize,
        pixels.capacity(),
        average_calls,
        cache_bytes,
        generated_rows,
    );
    if halo == 0 {
        return Ok(egui::ColorImage::new(
            [size[0] as usize, size[1] as usize],
            pixels,
        ));
    }
    let mut cropped = Vec::with_capacity(size[0] as usize * size[1] as usize);
    for y in halo..halo + size[1] {
        let start = (y as usize * expanded[0] as usize) + halo as usize;
        cropped.extend_from_slice(&pixels[start..start + size[0] as usize]);
    }
    Ok(egui::ColorImage::new(
        [size[0] as usize, size[1] as usize],
        cropped,
    ))
}
fn average_block(
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    x: f64,
    y: f64,
    size: f64,
) -> [u8; 4] {
    let sx = f64::from(source.width) / document.width();
    let sy = f64::from(source.height) / document.height();
    average_samples(
        source,
        sampling::span(x, size, document.min.x, sx, source.width),
        sampling::span(y, size, document.min.y, sy, source.height),
    )
}

fn average_samples(source: &SourceFrame, (x0, x1): (u32, u32), (y0, y1): (u32, u32)) -> [u8; 4] {
    if source.known_opaque {
        // With alpha 255, the common factor cancels exactly before integer
        // division. Keep the same sample bounds and truncation as the weighted path.
        let mut sums = [0_u64; 3];
        for py in y0..y1 {
            let row = py as usize * source.width as usize;
            let start = (row + x0 as usize) * 4;
            let end = (row + x1 as usize) * 4;
            for pixel in source.pixels.as_ref()[start..end].chunks_exact(4) {
                sums[0] += u64::from(pixel[0]);
                sums[1] += u64::from(pixel[1]);
                sums[2] += u64::from(pixel[2]);
            }
        }
        let count = u64::from(x1 - x0) * u64::from(y1 - y0);
        return [
            (sums[0] / count) as u8,
            (sums[1] / count) as u8,
            (sums[2] / count) as u8,
            255,
        ];
    }
    #[cfg(test)]
    performance::record_weighted_samples(u64::from(x1 - x0) * u64::from(y1 - y0));
    let mut sums = [0_u64; 4];
    for py in y0..y1 {
        for px in x0..x1 {
            let offset = (py as usize * source.width as usize + px as usize) * 4;
            let p = &source.pixels.as_ref()[offset..offset + 4];
            for c in 0..3 {
                sums[c] += u64::from(p[c]) * u64::from(p[3]);
            }
            sums[3] += u64::from(p[3]);
        }
    }
    let alpha = sums[3];
    if alpha == 0 {
        [0; 4]
    } else {
        [
            sums[0].checked_div(alpha).unwrap_or(0) as u8,
            sums[1].checked_div(alpha).unwrap_or(0) as u8,
            sums[2].checked_div(alpha).unwrap_or(0) as u8,
            (alpha / (u64::from(x1 - x0) * u64::from(y1 - y0))) as u8,
        ]
    }
}

fn blur(pixels: &mut [Color32], size: [u32; 2], radius: usize) {
    let width = size[0] as usize;
    let height = size[1] as usize;
    if width == 0 || height == 0 || radius == 0 {
        return;
    }
    let mut horizontal = vec![Color32::TRANSPARENT; pixels.len()];
    for (input, output) in pixels
        .chunks_exact(width)
        .zip(horizontal.chunks_exact_mut(width))
    {
        let mut sums = [0_u64; 4];
        let mut lo = 0;
        let mut hi = 0;
        for (x, output) in output.iter_mut().enumerate() {
            let end = (x + radius + 1).min(width);
            while hi < end {
                for (sum, channel) in sums.iter_mut().zip(input[hi].to_array()) {
                    *sum += u64::from(channel);
                }
                hi += 1;
            }
            let start = x.saturating_sub(radius);
            while lo < start {
                for (sum, channel) in sums.iter_mut().zip(input[lo].to_array()) {
                    *sum -= u64::from(channel);
                }
                lo += 1;
            }
            let p = blur_average(sums, hi - lo);
            *output = Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]);
        }
    }
    // Walk neighboring columns together so the vertical window reuses cache
    // lines. A fixed stack buffer keeps image-memory reservations unchanged.
    const COLUMNS: usize = 64;
    for left in (0..width).step_by(COLUMNS) {
        let columns = COLUMNS.min(width - left);
        let mut sums = [[0_u64; 4]; COLUMNS];
        let mut lo = 0;
        let mut hi = 0;
        for y in 0..height {
            let end = (y + radius + 1).min(height);
            while hi < end {
                let start = hi * width + left;
                for (sum, pixel) in sums[..columns]
                    .iter_mut()
                    .zip(&horizontal[start..start + columns])
                {
                    for (sum, channel) in sum.iter_mut().zip(pixel.to_array()) {
                        *sum += u64::from(channel);
                    }
                }
                hi += 1;
            }
            let top = y.saturating_sub(radius);
            while lo < top {
                let start = lo * width + left;
                for (sum, pixel) in sums[..columns]
                    .iter_mut()
                    .zip(&horizontal[start..start + columns])
                {
                    for (sum, channel) in sum.iter_mut().zip(pixel.to_array()) {
                        *sum -= u64::from(channel);
                    }
                }
                lo += 1;
            }
            let start = y * width + left;
            for (sum, output) in sums[..columns]
                .iter()
                .zip(&mut pixels[start..start + columns])
            {
                let p = blur_average(*sum, hi - lo);
                *output = Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]);
            }
        }
    }
}
// Both blur callers cap the radius at 512, hence at most 1025 samples.
// For an 8-bit channel sum s <= 255*n and n <= 1025, multiplying by
// ceil(2^32/n) then shifting is exactly floor(s/n): the possible upward
// error cannot reach the next quotient because 255*n*(n-1) < 2^32.
// Larger windows retain ordinary division below.
const BLUR_RECIPROCALS: [u64; 1026] = {
    let mut values = [0; 1026];
    let mut n = 1;
    while n < values.len() {
        values[n] = (1_u64 << 32).div_ceil(n as u64);
        n += 1;
    }
    values
};
fn blur_average(sums: [u64; 4], count: usize) -> [u8; 4] {
    debug_assert!(count > 0);
    if let Some(&inverse) = BLUR_RECIPROCALS.get(count) {
        sums.map(|sum| ((sum * inverse) >> 32) as u8)
    } else {
        sums.map(|sum| (sum / count as u64) as u8)
    }
}

fn cairo_matrix(
    transform: Affine<Local, GlobalLogical>,
    output: Rect<GlobalLogical>,
) -> cairo::Matrix {
    cairo::Matrix::new(
        transform.xx,
        transform.yx,
        transform.xy,
        transform.yy,
        transform.tx - output.min.x,
        transform.ty - output.min.y,
    )
}

fn expand_rect(rect: Rect<GlobalLogical>, amount: f64) -> Rect<GlobalLogical> {
    Rect {
        min: Point::new(rect.min.x - amount, rect.min.y - amount),
        max: Point::new(rect.max.x + amount, rect.max.y + amount),
    }
}

fn rounded_rectangle_path(context: &cairo::Context, bounds: Rect<Local>, radius: f64) {
    let radius = radius
        .max(0.0)
        .min(bounds.width().abs() / 2.0)
        .min(bounds.height().abs() / 2.0);
    context.new_path();
    if radius <= f64::EPSILON {
        context.rectangle(bounds.min.x, bounds.min.y, bounds.width(), bounds.height());
        return;
    }
    context.arc(
        bounds.max.x - radius,
        bounds.min.y + radius,
        radius,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    context.arc(
        bounds.max.x - radius,
        bounds.max.y - radius,
        radius,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    context.arc(
        bounds.min.x + radius,
        bounds.max.y - radius,
        radius,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    context.arc(
        bounds.min.x + radius,
        bounds.min.y + radius,
        radius,
        std::f64::consts::PI,
        std::f64::consts::PI * 1.5,
    );
    context.close_path();
}

fn ellipse_path(context: &cairo::Context, bounds: Rect<Local>) {
    let _ = context.save();
    context.translate(
        bounds.min.x.midpoint(bounds.max.x),
        bounds.min.y.midpoint(bounds.max.y),
    );
    context.scale(bounds.width() / 2.0, bounds.height() / 2.0);
    context.new_path();
    context.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
    let _ = context.restore();
}

fn fill_and_stroke(context: &cairo::Context, fill: Rgba, stroke: Rgba, stroke_width: f64) {
    set_source(context, fill);
    let _ = context.fill_preserve();
    set_source(context, stroke);
    context.set_line_width(stroke_width.max(0.5));
    let _ = context.stroke();
}

fn set_source(context: &cairo::Context, color: Rgba) {
    context.set_source_rgba(
        f64::from(color.red),
        f64::from(color.green),
        f64::from(color.blue),
        f64::from(color.alpha),
    );
}

fn draw_polyline(
    context: &cairo::Context,
    object: &SceneObject,
    samples: &[StrokeSample],
    width: f64,
    color: Rgba,
    output: Rect<GlobalLogical>,
) {
    let Some(first) = samples.first() else {
        return;
    };
    let first = object.transform.transform_point(first.position);
    context.new_path();
    context.move_to(first.x - output.min.x, first.y - output.min.y);
    if samples.len() == 1 {
        context.line_to(first.x - output.min.x, first.y - output.min.y);
    }
    for sample in samples.iter().skip(1) {
        let point = object.transform.transform_point(sample.position);
        context.line_to(point.x - output.min.x, point.y - output.min.y);
    }
    set_source(context, color);
    context.set_line_width(width.max(0.5));
    context.set_line_cap(cairo::LineCap::Round);
    context.set_line_join(cairo::LineJoin::Round);
    let _ = context.stroke();
}

fn draw_arrow(
    context: &cairo::Context,
    object: &SceneObject,
    arrow: &ArrowObject,
    output: Rect<GlobalLogical>,
) {
    let start = object.transform.transform_point(arrow.start);
    let end = object.transform.transform_point(arrow.end);
    let gradient = cairo::LinearGradient::new(
        start.x - output.min.x,
        start.y - output.min.y,
        end.x - output.min.x,
        end.y - output.min.y,
    );
    for (offset, color) in [
        (0., arrow.stroke_color),
        (1., arrow.end_color.unwrap_or(arrow.stroke_color)),
    ] {
        gradient.add_color_stop_rgba(
            offset,
            f64::from(color.red),
            f64::from(color.green),
            f64::from(color.blue),
            f64::from(color.alpha),
        );
    }
    let _ = context.set_source(&gradient);
    for polygon in cookie_cutter_core::shapes::arrow_polygons(object, arrow) {
        if let Some(first) = polygon.first() {
            context.move_to(first.x - output.min.x, first.y - output.min.y);
            for p in &polygon[1..] {
                context.line_to(p.x - output.min.x, p.y - output.min.y);
            }
            context.close_path();
        }
    }
    // One fill avoids darker overlapping heads on translucent arrows.
    context.set_fill_rule(cairo::FillRule::Winding);
    let _ = context.fill();
}

fn draw_step(
    context: &cairo::Context,
    object: &SceneObject,
    step: &StepObject,
    output: Rect<GlobalLogical>,
) {
    let local = object.local_bounds;
    let center_local = Point::new(
        local.min.x.midpoint(local.max.x),
        local.min.y.midpoint(local.max.y),
    );
    let radius_x = local.width() / 2.0;
    let radius_y = local.height() / 2.0;
    context.new_path();
    for index in 0..64 {
        let angle = std::f64::consts::TAU * f64::from(index) / 64.0;
        let point = object.transform.transform_point(Point::new(
            center_local.x + angle.cos() * radius_x,
            center_local.y + angle.sin() * radius_y,
        ));
        if index == 0 {
            context.move_to(point.x - output.min.x, point.y - output.min.y);
        } else {
            context.line_to(point.x - output.min.x, point.y - output.min.y);
        }
    }
    context.close_path();
    if let Some(triangle) = cookie_cutter_core::step::StepGeometry::new(local, step.start).pointer {
        for (index, point) in triangle.into_iter().enumerate() {
            let point = object.transform.transform_point(point);
            if index == 0 {
                context.move_to(point.x - output.min.x, point.y - output.min.y);
            } else {
                context.line_to(point.x - output.min.x, point.y - output.min.y);
            }
        }
        context.close_path();
    }
    set_source(context, step.fill_color);
    let _ = context.fill();
    let center = object.transform.transform_point(center_local);
    let center_x = center.x - output.min.x;
    let center_y = center.y - output.min.y;
    let horizontal = object
        .transform
        .transform_point(Point::new(local.max.x, center_local.y));
    let vertical = object
        .transform
        .transform_point(Point::new(center_local.x, local.max.y));
    let width = 2.0 * (horizontal.x - center.x).hypot(horizontal.y - center.y);
    let height = 2.0 * (vertical.x - center.x).hypot(vertical.y - center.y);
    let text_size = width.min(height) / 2.0;
    let layout = pangocairo::functions::create_layout(context);
    layout.set_text(&step.label.to_string());
    let font = pango::FontDescription::from_string(&format!("Sans Bold {}", text_size.max(8.0)));
    layout.set_font_description(Some(&font));
    let (text_width, text_height) = layout.pixel_size();
    context.move_to(
        center_x - f64::from(text_width) / 2.0,
        center_y - f64::from(text_height) / 2.0,
    );
    set_source(context, step.text_color);
    pangocairo::functions::show_layout(context, &layout);
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the validated bounded text rectangle is clamped by Pango's signed layout width"
)]
fn draw_text(
    context: &cairo::Context,
    object: &SceneObject,
    text: &TextObject,
    output: Rect<GlobalLogical>,
) {
    let bounds = object.global_bounds();
    let layout = pangocairo::functions::create_layout(context);
    layout.set_text(&text.text);
    let mut font = pango::FontDescription::new();
    font.set_family(&text.font_family);
    // Scene sizes and cosmic-text measurements are logical pixels, not points.
    font.set_absolute_size(text.font_size.max(1.0) * f64::from(pango::SCALE));
    font.set_weight(text_weight(text.weight));
    layout.set_font_description(Some(&font));
    layout.set_alignment(text_alignment(text.alignment));
    if text.wrap_width.is_some() {
        layout.set_width(
            (bounds.width().max(1.0) * f64::from(pango::SCALE)).min(f64::from(i32::MAX)) as i32,
        );
        layout.set_wrap(pango::WrapMode::WordChar);
    }
    let offset = text
        .vertical_alignment
        .offset(bounds.height(), f64::from(layout.pixel_size().1));
    context.move_to(
        bounds.min.x - output.min.x,
        bounds.min.y - output.min.y + offset,
    );
    set_source(context, text.color);
    pangocairo::functions::show_layout(context, &layout);
}

const fn text_alignment(alignment: TextAlignment) -> pango::Alignment {
    match alignment {
        TextAlignment::Left => pango::Alignment::Left,
        TextAlignment::Center => pango::Alignment::Center,
        TextAlignment::Right => pango::Alignment::Right,
    }
}

const fn text_weight(weight: TextWeight) -> pango::Weight {
    match weight {
        TextWeight::Light => pango::Weight::Light,
        TextWeight::Normal => pango::Weight::Normal,
        TextWeight::Medium => pango::Weight::Medium,
        TextWeight::Semibold => pango::Weight::Semibold,
        TextWeight::Bold => pango::Weight::Bold,
        TextWeight::Black => pango::Weight::Heavy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::scene::{BrushObject, ShapeStyle};
    use cookie_cutter_shared_memory::{SharedPixels, seal_pixels};
    #[test]
    fn outline_palettes_support_empty_solid_multiple_colors_and_animation() {
        let paint = |colors: &[cookie_cutter_core::config::HexColor], speed, time| {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                selection_outline(
                    &ctx.layer_painter(egui::LayerId::background()),
                    vec![
                        Pos2::new(10., 10.),
                        Pos2::new(34., 10.),
                        Pos2::new(34., 30.),
                        Pos2::new(10., 30.),
                    ],
                    colors,
                    speed,
                    time,
                );
            });
            output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Path(path) => Some(path),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let colors: Vec<_> = ["#ff0000", "#00ff00", "#0000ff", "#abcdef80"]
            .into_iter()
            .map(|value| cookie_cutter_core::config::HexColor(value.into()))
            .collect();
        assert!(paint(&[], 24., 0.).is_empty());
        assert_eq!(paint(&colors[..1], 24., 0.).len(), 1);
        assert_eq!(paint(&colors[..1], 24., 0.), paint(&colors[..1], 24., 1.));
        let static_paths = paint(&colors, 0., 0.);
        for color in &colors {
            assert!(
                static_paths.iter().any(|path| path.stroke.color
                    == egui::epaint::ColorMode::Solid(outline_color(color)))
            );
        }
        assert_eq!(static_paths, paint(&colors, 0., 1.));
        assert_ne!(paint(&colors, 24., 0.), paint(&colors, 24., 0.1));
    }
    fn source(width: u32, height: u32, pixels: &[u8]) -> SourceFrame {
        let fd = seal_pixels(pixels).unwrap();
        SourceFrame {
            known_opaque: false,
            output_name: "test".into(),
            width,
            height,
            pixels: SharedPixels::from_fd(fd, pixels.len(), pixels.len()).unwrap(),
        }
    }
    fn object(payload: SceneObjectPayload) -> SceneObject {
        SceneObject::new(
            Affine::new(1., 0., 0., 1., 0., 0.),
            Rect::from_xywh(0., 0., 32., 32.).unwrap(),
            payload,
        )
        .unwrap()
    }
    #[test]
    fn unboxed_text_uses_pixel_sizes_and_needs_no_trailing_spaces() {
        let mut text = TextObject {
            text: "0 -> 1 hello world".into(),
            font_family: "DejaVu Sans".into(),
            font_size: 24.,
            resolved_faces: vec![],
            wrap_width: None,
            alignment: TextAlignment::Left,
            vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
            box_height: None,
            weight: TextWeight::Normal,
            color: Rgba::RED,
        };
        let mut object = object(SceneObjectPayload::Text(text.clone()));
        // Cosmic-text's natural width for this string is under 220 logical pixels.
        // A point-sized 24pt Pango layout incorrectly needs about 270 pixels.
        object.local_bounds = Rect::from_xywh(0., 0., 220., 36.).unwrap();
        let render = |text: &TextObject| {
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 80).unwrap();
            let ctx = cairo::Context::new(&surface).unwrap();
            draw_text(&ctx, &object, text, object.global_bounds());
            drop(ctx);
            surface.flush();
            surface.data().unwrap().to_vec()
        };
        let natural = render(&text);
        assert!(natural.chunks_exact(4).any(|p| p[3] > 0));
        for row in natural.chunks_exact(1600) {
            assert!(
                row[220 * 4..].iter().all(|byte| *byte == 0),
                "text extends past its natural box"
            );
        }
        text.text.push_str("                ");
        assert_eq!(natural, render(&text));
    }

    // Reconstruct the nearest-sampled preview mesh at pixel centers and
    // compare with the original Cairo raster, including monitor boundaries.
    #[test]
    fn compact_shape_previews_match_full_tiles() {
        use cookie_cutter_core::config::{ArrowHead, ShapeKind};
        let frame = source(641, 480, &[255; 641 * 480 * 4]);
        let document = Rect::from_xywh(-641., 0., 641., 480.).unwrap();
        let check = |shape: SceneObject| {
            let bounds = align(
                annotation_bounds(&shape).intersection(document).unwrap(),
                1.,
            );
            let size = [bounds.width() as u32, bounds.height() as u32];
            let mut surface =
                draw_surface(&shape, &[], &frame, document, bounds, 1., size).unwrap();
            let stride = surface.stride() as usize;
            let bytes = surface.data().unwrap();
            let (image, mesh) =
                preview::pack_shape(&shape, bounds, true, &bytes, stride, size).unwrap();
            let mut actual = vec![Color32::TRANSPARENT; size[0] as usize * size[1] as usize];
            for quad in mesh.vertices.chunks_exact(4) {
                let a = quad[0];
                let b = quad[3];
                for y in a.pos.y as usize..b.pos.y as usize {
                    for x in a.pos.x as usize..b.pos.x as usize {
                        let f =
                            (egui::pos2(x as f32 + 0.5, y as f32 + 0.5) - a.pos) / (b.pos - a.pos);
                        let uv = a.uv + (b.uv - a.uv) * f;
                        actual[y * size[0] as usize + x] = image[(
                            (uv.x * image.size[0] as f32) as usize,
                            (uv.y * image.size[1] as f32) as usize,
                        )];
                    }
                }
            }
            let expected = surface_image(&bytes, stride, size);
            let diff = expected
                .pixels
                .iter()
                .zip(actual)
                .position(|(a, b)| *a != b);
            assert_eq!(diff, None, "{:?}", shape.payload);
        };
        for x in [-940., -625.25, -463.] {
            for radius in [0., 15.5] {
                let mut rect = object(SceneObjectPayload::Rectangle(ShapeStyle {
                    shape: ShapeKind::Rectangle,
                    sides: 5.,
                    stroke_width: 3.5,
                    stroke_color: Rgba::RED,
                    fill_color: Rgba {
                        alpha: 0.3,
                        ..Rgba::RED
                    },
                    corner_radius: radius,
                }));
                rect.local_bounds = Rect::from_xywh(0., 0., 593.5, 420.25).unwrap();
                rect.transform.tx = x;
                rect.transform.ty = 16.75;
                check(rect);
            }
        }
        for (from, to) in [
            ((-960., 40.), (-36., 420.)),
            ((-112., 25.), (-640., 580.)),
            ((-620., 324.), (200., -100.)),
            ((-341., -100.), (-127., 520.)),
        ] {
            check(object(SceneObjectPayload::Arrow(ArrowObject {
                start: Point::new(from.0, from.1),
                end: Point::new(to.0, to.1),
                stroke_color: Rgba::RED,
                end_color: Some(Rgba {
                    alpha: 0.5,
                    ..Rgba::RED
                }),
                stroke_width: 3.,
                end_stroke_width: 7.,
                start_head: ArrowHead::Circle,
                end_head: ArrowHead::Filled,
                head_size: 32.,
                end_head_size: Some(40.),
            })));
        }
    }

    #[test]
    fn arrow_endpoint_colors_and_opacities_reach_the_shared_renderer() {
        use cookie_cutter_core::config::ArrowHead;
        let arrow = ArrowObject {
            start: Point::new(10., 30.),
            end: Point::new(190., 30.),
            stroke_color: Rgba {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            },
            end_color: Some(Rgba {
                red: 0.,
                green: 0.,
                blue: 1.,
                alpha: 0.5,
            }),
            stroke_width: 20.,
            end_stroke_width: 20.,
            start_head: ArrowHead::None,
            end_head: ArrowHead::None,
            head_size: 10.,
            end_head_size: Some(40.),
        };
        let object = object(SceneObjectPayload::Arrow(arrow.clone()));
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 200, 60).unwrap();
        let ctx = cairo::Context::new(&surface).unwrap();
        draw_arrow(
            &ctx,
            &object,
            &arrow,
            Rect::from_xywh(0., 0., 200., 60.).unwrap(),
        );
        drop(ctx);
        surface.flush();
        let data = surface.data().unwrap();
        for x in [20, 100, 180] {
            let color = cookie_cutter_core::shapes::arrow_color_at(
                &object,
                &arrow,
                Point::new(f64::from(x) + 0.5, 30.5),
            );
            let offset = (30 * 200 + x as usize) * 4;
            let pixel = &data[offset..offset + 4];
            for (actual, expected) in pixel.iter().zip([
                color.blue * color.alpha,
                color.green * color.alpha,
                color.red * color.alpha,
                color.alpha,
            ]) {
                assert!(
                    (f32::from(*actual) - expected * 255.).abs() <= 2.,
                    "{x}: {pixel:?} vs {color:?}"
                );
            }
        }
    }

    #[test]
    fn large_arrow_tiles_include_every_painted_pixel() {
        use cookie_cutter_core::config::ArrowHead;
        for head in [
            ArrowHead::None,
            ArrowHead::Filled,
            ArrowHead::Open,
            ArrowHead::Circle,
            ArrowHead::Diamond,
            ArrowHead::Bar,
        ] {
            for (dx, dy) in [(220., 0.), (0., 220.), (-160., 160.), (160., -160.)] {
                for scale in [1., 1.25, 2.] {
                    let arrow = ArrowObject {
                        end_color: None,
                        end_head_size: None,
                        start: Point::new(300., 300.),
                        end: Point::new(300. + dx, 300. + dy),
                        stroke_width: 4.,
                        end_stroke_width: 40.,
                        head_size: 150.,
                        start_head: head,
                        end_head: head,
                        stroke_color: Rgba::RED,
                    };
                    let object = object(SceneObjectPayload::Arrow(arrow.clone()));
                    let tile = align(arrow_render_bounds(&object, &arrow), scale);
                    let mut surface =
                        cairo::ImageSurface::create(cairo::Format::ARgb32, 1200, 1200).unwrap();
                    let ctx = cairo::Context::new(&surface).unwrap();
                    ctx.scale(scale, scale);
                    draw_arrow(
                        &ctx,
                        &object,
                        &arrow,
                        Rect::from_xywh(0., 0., 600., 600.).unwrap(),
                    );
                    drop(ctx);
                    surface.flush();
                    for (y, row) in surface.data().unwrap().chunks_exact(4800).enumerate() {
                        for (x, _) in row.chunks_exact(4).enumerate().filter(|(_, p)| p[3] > 0) {
                            assert!(
                                tile.contains(Point::new(x as f64 / scale, y as f64 / scale)),
                                "{head:?}: {x},{y} outside {tile:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn vertical_alignment_moves_rendered_text_inside_its_box() {
        use cookie_cutter_core::config::VerticalAlignment;
        let mut tops = vec![];
        for alignment in [
            VerticalAlignment::Top,
            VerticalAlignment::Middle,
            VerticalAlignment::Bottom,
        ] {
            let text = TextObject {
                text: "Hello".into(),
                font_family: "sans-serif".into(),
                font_size: 18.,
                resolved_faces: vec![],
                wrap_width: Some(200.),
                alignment: TextAlignment::Left,
                vertical_alignment: alignment,
                box_height: Some(200.),
                weight: TextWeight::Normal,
                color: Rgba::RED,
            };
            let mut object = object(SceneObjectPayload::Text(text.clone()));
            object.local_bounds = Rect::from_xywh(0., 0., 200., 200.).unwrap();
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 200, 200).unwrap();
            let ctx = cairo::Context::new(&surface).unwrap();
            draw_text(&ctx, &object, &text, object.global_bounds());
            drop(ctx);
            surface.flush();
            let data = surface.data().unwrap();
            tops.push(
                data.chunks_exact(800)
                    .position(|row| row.chunks_exact(4).any(|p| p[3] > 0))
                    .unwrap(),
            );
        }
        assert!(tops[1] > tops[0] + 60 && tops[2] > tops[1] + 60, "{tops:?}");
    }
    #[test]
    fn blur_reads_source_outside_the_effect_rectangle() {
        let mut pixels = vec![0_u8; 32 * 32 * 4];
        for y in 0..32 {
            for x in 0..32 {
                let p = &mut pixels[(y * 32 + x) * 4..][..4];
                p[3] = 255;
                if x < 16 {
                    p[..3].fill(255);
                }
            }
        }
        let source = source(32, 32, &pixels);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let selected = Rect::from_xywh(16., 8., 8., 16.).unwrap();
        let result = effect(
            &object(SceneObjectPayload::Blur { radius: 4. }),
            &source,
            document,
            selected,
            1.,
            [8, 16],
        )
        .unwrap();
        assert!(
            result.pixels[8 * 8].r() > 50,
            "outside white pixels must blur into the black selection"
        );
        assert_eq!(result.pixels[8 * 8 + 7].r(), 0);
    }
    #[test]
    fn incremental_stroke_pixels_match_full_cairo_at_seams_and_after_reversals() {
        let ctx = egui::Context::default();
        let doc = Rect::from_xywh(-640., 15., 640., 480.).unwrap();
        let source = source(640, 480, &[255; 640 * 480 * 4]);
        for (width, hardness) in [(23., 0.25), (2.5, 0.), (68., 1.)] {
            let mut content =
                Content::new(cookie_cutter_core::ImageMemoryBudget::new(32 * 1024 * 1024));
            content.set_native_preview(true);
            let mut samples = Vec::new();
            for (x, y) in [
                (0., 0.),
                (211.25, 444.),
                (443., 31.),
                (481., 56.5),
                (630., 450.),
                (250., 30.),
                (192., 192.),
                (90., 410.),
            ] {
                samples.push(StrokeSample {
                    position: Point::new(x, y),
                    pressure: 1.,
                    opacity: 1.,
                });
            }
            let mut stroke = object(SceneObjectPayload::Brush(BrushObject {
                samples: samples.clone(),
                size: width,
                hardness,
                color: Rgba::RED,
            }));
            stroke.transform.tx = -640.;
            stroke.transform.ty = 15.;
            stroke.local_bounds = Rect::from_xywh(0., 0., 640., 480.).unwrap();
            let mut textures = HashMap::new();
            for n in [3, 4, 5, 6, 8, 5] {
                let SceneObjectPayload::Brush(b) = &mut stroke.payload else {
                    unreachable!()
                };
                b.samples = samples[..n].to_vec();
                // Exercise the live tail and make sure settling without any
                // subsequent input still restores the canonical raster.
                content.settle_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
                content
                    .prepare_revision(
                        &ctx,
                        std::slice::from_ref(&stroke),
                        &source,
                        doc,
                        1.,
                        n as u64,
                        None,
                    )
                    .unwrap();
                content.settle_at = Some(std::time::Instant::now());
                content
                    .prepare_revision(
                        &ctx,
                        std::slice::from_ref(&stroke),
                        &source,
                        doc,
                        1.,
                        n as u64,
                        None,
                    )
                    .unwrap();
                assert!(content.settle_at.is_none());
                for (id, delta) in ctx.tex_manager().write().take_delta().set {
                    let egui::ImageData::Color(image) = delta.image;
                    textures.insert(id, image);
                }
                let expected = rasterize(&stroke, &[], &source, doc, doc, 1., [640, 480]).unwrap();
                let mut actual = vec![Color32::TRANSPARENT; 640 * 480];
                for shape in content.stroke.as_ref().unwrap().shapes(
                    doc,
                    egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(640., 480.)),
                    egui::Rect::EVERYTHING,
                ) {
                    let egui::Shape::Mesh(mesh) = shape.shape else {
                        panic!()
                    };
                    let origin = mesh.vertices[0].pos.round();
                    let image = &textures[&mesh.texture_id];
                    for (y, row) in image.pixels.chunks_exact(image.size[0]).enumerate() {
                        let start = (origin.y as usize + y) * 640 + origin.x as usize;
                        actual[start..start + row.len()].copy_from_slice(row);
                    }
                }
                let diff = actual
                    .iter()
                    .zip(&expected.pixels)
                    .enumerate()
                    .filter(|(_, (a, b))| a != b)
                    .map(|(i, _)| (i % 640, i / 640))
                    .collect::<Vec<_>>();
                assert!(
                    diff.is_empty(),
                    "{width} {n} {} {:?}",
                    diff.len(),
                    &diff[..diff.len().min(10)]
                );
            }
        }
    }

    #[test]
    fn brush_alpha_matches_four_channel_blur_with_cropped_edges() {
        for (w, h) in [(1, 1), (1, 127), (97, 1), (131, 43)] {
            for radius in [1, 4, 32, 512] {
                let size = [w, h];
                let mut expected: Vec<_> = (0..w * h)
                    .map(|i| {
                        let a = ((i * 31 + i / 7) % 256) as u8;
                        Color32::from_rgba_premultiplied(a, a, a, a)
                    })
                    .collect();
                let mut bytes: Vec<_> = expected.iter().flat_map(|c| c.to_array()).collect();
                blur(&mut expected, size, radius);
                blur_mask(&mut bytes, w as usize * 4, size, radius);
                assert!(
                    expected
                        .iter()
                        .zip(bytes.chunks_exact(4))
                        .all(|(c, p)| c.to_array() == p)
                );
            }
        }
    }

    #[test]
    fn preview_filter_reuses_covered_pixels_but_export_uses_exact_bounds() {
        let ctx = egui::Context::default();
        let mut content =
            Content::new(cookie_cutter_core::ImageMemoryBudget::new(64 * 1024 * 1024));
        let mut source = source(512, 512, &[15, 20, 30, 255].repeat(512 * 512));
        source.known_opaque = true;
        let document = Rect::from_xywh(-512., 0., 512., 512.).unwrap();
        let mut shape = object(SceneObjectPayload::Blur { radius: 3. });
        shape.transform.tx = -500.;
        shape.local_bounds = Rect::from_xywh(0., 0., 440., 440.).unwrap();
        content.set_native_preview(true);
        content
            .prepare(&ctx, std::slice::from_ref(&shape), &source, document, 1.)
            .unwrap();
        let id = content.tiles[&shape.id].texture.id();
        shape.local_bounds.max.x = 480.;
        content
            .prepare(&ctx, std::slice::from_ref(&shape), &source, document, 1.)
            .unwrap();
        assert_eq!(id, content.tiles[&shape.id].texture.id());
        shape.payload = SceneObjectPayload::Blur { radius: 8. };
        content
            .prepare(&ctx, std::slice::from_ref(&shape), &source, document, 1.)
            .unwrap();
        assert_ne!(id, content.tiles[&shape.id].texture.id());
        content.set_native_preview(false);
        content
            .prepare(&ctx, std::slice::from_ref(&shape), &source, document, 1.)
            .unwrap();
        assert_eq!(content.tiles[&shape.id].bounds, shape.global_bounds());
    }

    #[test]
    fn blur_average_matches_division_at_every_quotient_boundary() {
        for count in (1..=1025).chain([1026, 16_385, 100_000]) {
            let n = count as u64;
            for quotient in 0..=255 {
                for remainder in [0, n - 1] {
                    let sum = quotient * n + remainder;
                    if sum > 255 * n {
                        continue;
                    }
                    let sums = [sum, 255 * n - sum, 0, 255 * n];
                    assert_eq!(
                        blur_average(sums, count),
                        sums.map(|s| (s / n) as u8),
                        "window {count}, sum {sum}"
                    );
                }
            }
        }
    }

    #[test]
    fn box_blur_preserves_edge_normalization_and_premultiplied_channels() {
        let original = [
            [10, 20, 30, 40],
            [70, 80, 90, 100],
            [110, 120, 130, 140],
            [150, 160, 170, 180],
        ]
        .map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]));
        let mut unchanged = original;
        blur(&mut unchanged, [2, 2], 0);
        assert_eq!(unchanged, original);
        let mut averaged = original;
        blur(&mut averaged, [2, 2], 1);
        assert_eq!(averaged.map(|p| p.to_array()), [[85, 95, 105, 115]; 4]);
    }

    #[test]
    fn box_blur_matches_direct_separable_averages_across_tile_boundaries() {
        // A direct window sum is deliberately independent of the sliding sums
        // and tiled traversal used by the production implementation.
        fn reference(
            pixels: &[Color32],
            width: usize,
            height: usize,
            radius: usize,
        ) -> Vec<Color32> {
            let mut horizontal = pixels.to_vec();
            let mut result = pixels.to_vec();
            for y in 0..height {
                for x in 0..width {
                    let window = &pixels[y * width + x.saturating_sub(radius)
                        ..y * width + (x + radius + 1).min(width)];
                    let sums = window.iter().fold([0_u64; 4], |mut sum, pixel| {
                        for (sum, channel) in sum.iter_mut().zip(pixel.to_array()) {
                            *sum += u64::from(channel);
                        }
                        sum
                    });
                    let p = sums.map(|sum| (sum / window.len() as u64) as u8);
                    horizontal[y * width + x] =
                        Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]);
                }
            }
            for y in 0..height {
                for x in 0..width {
                    let top = y.saturating_sub(radius);
                    let bottom = (y + radius + 1).min(height);
                    let mut sum = [0_u64; 4];
                    for row in top..bottom {
                        for (sum, channel) in
                            sum.iter_mut().zip(horizontal[row * width + x].to_array())
                        {
                            *sum += u64::from(channel);
                        }
                    }
                    let p = sum.map(|sum| (sum / (bottom - top) as u64) as u8);
                    result[y * width + x] =
                        Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]);
                }
            }
            result
        }
        for width in [0, 1, 2, 63, 64, 65, 127, 128, 129, 193] {
            for height in [0, 1, 2, 7, 18] {
                for radius in [0, 1, 3, 32, 512] {
                    let pixels = (0..width * height)
                        .map(|i| {
                            Color32::from_rgba_unmultiplied(
                                (i * 17 % 256) as u8,
                                (i * 31 % 256) as u8,
                                (i * 43 % 256) as u8,
                                [0, 1, 127, 254, 255][i % 5],
                            )
                        })
                        .collect::<Vec<_>>();
                    let expected = reference(&pixels, width, height, radius);
                    let mut actual = pixels;
                    blur(&mut actual, [width as u32, height as u32], radius);
                    assert_eq!(actual, expected, "{width}x{height}, radius {radius}");
                }
            }
        }
    }

    #[test]
    fn pixelation_averages_alpha_and_color_instead_of_picking_a_source_pixel() {
        let source = source(2, 1, &[255, 0, 0, 255, 0, 0, 255, 0]);
        let document = Rect::from_xywh(0., 0., 2., 1.).unwrap();
        assert_eq!(
            average_block(&source, document, 0., 0., 2.),
            [255, 0, 0, 127]
        );
    }
    #[test]
    fn censor_reuses_a_solid_texture_only_while_the_sampled_color_matches() {
        let ctx = egui::Context::default();
        let pixels: Vec<_> = (0..256 * 64)
            .flat_map(|i| {
                if i % 256 < 128 {
                    [11, 25, 33, 255]
                } else {
                    [200, 155, 33, 255]
                }
            })
            .collect();
        let frame = source(256, 64, &pixels);
        let doc = Rect::from_xywh(0., 0., 256., 64.).unwrap();
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024));
        content.set_native_preview(true);
        let mut censor = object(SceneObjectPayload::SmartCensor);
        let mut paint = |x| {
            censor.transform.tx = x;
            content
                .prepare(&ctx, std::slice::from_ref(&censor), &frame, doc, 1.)
                .unwrap();
            let tile = &content.tiles[&censor.id];
            assert_eq!(tile.texture.size(), [1, 1]);
            (tile.texture.id(), tile.solid, tile.bounds)
        };
        let first = paint(4.);
        let moved = paint(45.);
        assert_eq!(first.0, moved.0);
        assert_ne!(first.2, moved.2);
        let changed = paint(150.);
        assert_ne!(first.0, changed.0);
        assert_ne!(first.1, changed.1);
    }

    #[test]
    fn live_eraser_reuses_distant_pages_and_settles_to_original_compositing() {
        let ctx = egui::Context::default();
        let frame = source(400, 80, &[255; 400 * 80 * 4]);
        let doc = Rect::from_xywh(0., 0., 400., 80.).unwrap();
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024));
        content.set_native_preview(true);
        let mut shape = object(SceneObjectPayload::SmartCensor);
        shape.local_bounds = Rect::from_xywh(0., 0., 400., 80.).unwrap();
        let point = |x| StrokeSample {
            position: Point::new(x, 32.),
            pressure: 1.,
            opacity: 1.,
        };
        let mut erase = object(SceneObjectPayload::Eraser {
            samples: vec![point(8.), point(33.)],
            width: 15.,
            hardness: 0.4,
        });
        let mut ids = |erase: &SceneObject| {
            content.settle_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
            content
                .prepare(&ctx, &[shape.clone(), erase.clone()], &frame, doc, 1.)
                .unwrap();
            content.erasing[&shape.id]
                .shapes(
                    doc,
                    egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(400., 80.)),
                    egui::Rect::EVERYTHING,
                )
                .map(|s| s.shape.texture_id())
                .collect::<Vec<_>>()
        };
        let before = ids(&erase);
        if let SceneObjectPayload::Eraser { samples, .. } = &mut erase.payload {
            samples.push(point(117.));
        }
        let after = ids(&erase);
        assert_ne!(before[0], after[0]);
        assert_eq!(before.last(), after.last());
        content.settle_stroke();
        content
            .prepare(&ctx, &[shape.clone(), erase.clone()], &frame, doc, 1.)
            .unwrap();
        assert!(content.erasing.is_empty());
        let tile = &content.tiles[&shape.id];
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(id, _)| *id == tile.texture.id())
            .unwrap()
            .1
            .image;
        assert_eq!(
            image.pixels,
            rasterize(&shape, &[erase], &frame, doc, doc, 1., [400, 80])
                .unwrap()
                .pixels
        );
    }

    #[test]
    fn distant_erasers_preserve_cached_tiles_but_soft_edges_invalidate_them() {
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024));
        let ctx = egui::Context::default();
        let source = source(128, 64, &[255; 128 * 64 * 4]);
        let doc = Rect::from_xywh(0., 0., 128., 64.).unwrap();
        let shape = object(SceneObjectPayload::SmartCensor);
        let mut eraser = object(SceneObjectPayload::Eraser {
            samples: vec![StrokeSample {
                position: Point::new(0., 16.),
                pressure: 1.,
                opacity: 1.,
            }],
            width: 20.,
            hardness: 0.,
        });
        let mut paint = |x| {
            eraser.transform.tx = x;
            content
                .prepare(&ctx, &[shape.clone(), eraser.clone()], &source, doc, 1.)
                .unwrap();
            content.tiles[&shape.id].texture.id()
        };
        let first = paint(100.);
        assert_eq!(first, paint(80.));
        assert_ne!(first, paint(43.));
    }

    #[test]
    fn soft_eraser_masks_annotations_and_keeps_source_separate() {
        let pixels = vec![255; 32 * 32 * 4];
        let source = source(32, 32, &pixels);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let rectangle = object(SceneObjectPayload::Rectangle(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: Rgba::RED,
            fill_color: Rgba::RED,
            stroke_width: 1.,
            corner_radius: 0.,
        }));
        let eraser = object(SceneObjectPayload::Eraser {
            samples: vec![
                StrokeSample {
                    position: Point::new(16., 0.),
                    pressure: 1.,
                    opacity: 1.,
                },
                StrokeSample {
                    position: Point::new(16., 32.),
                    pressure: 1.,
                    opacity: 1.,
                },
            ],
            width: 12.,
            hardness: 0.,
        });
        let result = rasterize(
            &rectangle,
            &[eraser],
            &source,
            document,
            document,
            1.,
            [32, 32],
        )
        .unwrap();
        assert_eq!(result.pixels[16 * 32 + 2].a(), 255);
        assert!(result.pixels[16 * 32 + 16].a() < 20);
        let edge = result.pixels[16 * 32 + 10].a();
        assert!(edge > 0 && edge < 255);
        assert!(source.pixels.as_ref().iter().all(|p| *p == 255));
    }
    #[test]
    fn brush_hardness_changes_the_edge_alpha() {
        let pixels = vec![255; 32 * 32 * 4];
        let source = source(32, 32, &pixels);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let make = |hardness| {
            object(SceneObjectPayload::Brush(BrushObject {
                samples: vec![
                    StrokeSample {
                        position: Point::new(16., 0.),
                        pressure: 1.,
                        opacity: 1.,
                    },
                    StrokeSample {
                        position: Point::new(16., 32.),
                        pressure: 1.,
                        opacity: 1.,
                    },
                ],
                size: 12.,
                hardness,
                color: Rgba::RED,
            }))
        };
        let hard = rasterize(&make(1.), &[], &source, document, document, 1., [32, 32]).unwrap();
        let soft = rasterize(&make(0.), &[], &source, document, document, 1., [32, 32]).unwrap();
        assert!(soft.pixels[16 * 32 + 9].a() > hard.pixels[16 * 32 + 9].a());
    }
    #[test]
    fn ordinary_blur_reuses_pixels_without_another_blur_workspace() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(16 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let source = source(128, 96, &[255; 128 * 96 * 4]);
        let document = Rect::from_xywh(0., 0., 128., 96.).unwrap();
        let mut object = object(SceneObjectPayload::Blur { radius: 4. });
        object.local_bounds = Rect::from_xywh(0., 0., 64., 64.).unwrap();
        content
            .prepare(&ctx, std::slice::from_ref(&object), &source, document, 1.)
            .unwrap();
        let _ = ctx.tex_manager().write().take_delta();
        // A crop of already blurred pixels must not need another filtering
        // workspace. The previous image's memory is enough for the new tile.
        budget.try_set_limit(budget.in_use()).unwrap();
        object.local_bounds = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        for x in [2., 4., 8., 16.] {
            object.transform.tx = x;
            content
                .prepare(&ctx, std::slice::from_ref(&object), &source, document, 1.)
                .unwrap();
            let _ = ctx.tex_manager().write().take_delta();
        }
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn ordinary_blur_cache_falls_back_when_only_legacy_scratch_fits() {
        let ctx = egui::Context::default();
        // Original path: 2*32*32*4 retained bytes + 40*40*16 scratch.
        let budget = cookie_cutter_core::ImageMemoryBudget::new(33_792);
        let mut content = Content::new(budget.clone());
        let source = source(128, 96, &[123; 128 * 96 * 4]);
        let document = Rect::from_xywh(0., 0., 128., 96.).unwrap();
        let mut object = object(SceneObjectPayload::Blur { radius: 4. });
        for x in [0., 8., 16.] {
            object.transform.tx = x;
            content
                .prepare(&ctx, std::slice::from_ref(&object), &source, document, 1.)
                .unwrap();
            let _ = ctx.tex_manager().write().take_delta();
        }
        assert!(budget.high_water() <= 33_792);
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn ordinary_blur_cache_releases_memory_for_other_annotations() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(16 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let source = source(128, 128, &[255; 128 * 128 * 4]);
        let document = Rect::from_xywh(0., 0., 128., 128.).unwrap();
        let mut blur = object(SceneObjectPayload::Blur { radius: 4. });
        blur.local_bounds = Rect::from_xywh(0., 0., 64., 64.).unwrap();
        content
            .prepare(&ctx, std::slice::from_ref(&blur), &source, document, 1.)
            .unwrap();
        let _ = ctx.tex_manager().write().take_delta();
        // 64*64*8 retained blur bytes + 36*36*(8+16) for the new
        // shape's retained tile and scratch. Optional cache bytes must yield.
        budget.try_set_limit(63_872).unwrap();
        let mut rectangle = object(SceneObjectPayload::Rectangle(
            cookie_cutter_core::scene::ShapeStyle {
                shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                sides: 5.,
                stroke_color: Rgba::RED,
                stroke_width: 0.,
                fill_color: Rgba::RED,
                corner_radius: 0.,
            },
        ));
        rectangle.transform.tx = 80.;
        rectangle.transform.ty = 80.;
        content
            .prepare(&ctx, &[blur, rectangle], &source, document, 1.)
            .unwrap();
        let _ = ctx.tex_manager().write().take_delta();
        assert!(budget.in_use() <= 63_872);
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn ordinary_blur_cache_invalidates_source_radius_and_zero_radius() {
        let ctx = egui::Context::default();
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(4 * 1024 * 1024));
        let document = Rect::from_xywh(0., 0., 64., 64.).unwrap();
        let mut object = object(SceneObjectPayload::Blur { radius: 1. });
        let mut frame = None;
        for source_seed in [1, 5] {
            drop(frame.take());
            let pixels: Vec<_> = (0..64 * 64)
                .flat_map(|i| [(i * source_seed * 17 % 256) as u8, 80, 120, 255])
                .collect();
            frame = Some(source(64, 64, &pixels));
            let source = frame.as_ref().unwrap();
            for radius in [0., 0.5, 7., 2., 0.] {
                object.payload = SceneObjectPayload::Blur { radius };
                // Source changes must invalidate even an unchanged object.
                content
                    .prepare(&ctx, std::slice::from_ref(&object), source, document, 1.)
                    .unwrap();
                let expected = effect(
                    &object,
                    source,
                    document,
                    object.global_bounds(),
                    1.,
                    [32, 32],
                )
                .unwrap();
                let texture = content.tiles[&object.id].texture.id();
                let delta = ctx.tex_manager().write().take_delta();
                if let Some((_, uploaded)) = delta.set.into_iter().find(|(id, _)| *id == texture) {
                    let egui::ImageData::Color(actual) = uploaded.image;
                    assert_eq!(actual.pixels, expected.pixels);
                } else {
                    panic!("changed blur did not upload its new pixels");
                }
            }
        }
    }

    #[test]
    fn ordinary_blur_uploads_match_uncached_pixels_while_moving_and_resizing() {
        for scale in [0.75, 1., 1.25, 1.5, 2.] {
            for (ox, oy) in [(0., 0.), (-80., -64.), (7.1, 9.3)] {
                let ctx = egui::Context::default();
                let mut content =
                    Content::new(cookie_cutter_core::ImageMemoryBudget::new(16 * 1024 * 1024));
                let pixels: Vec<_> = (0..96 * 80)
                    .flat_map(|i| {
                        [
                            (i * 17 % 256) as u8,
                            (i * 31 % 256) as u8,
                            (i * 43 % 256) as u8,
                            [0, 1, 127, 254, 255][i % 5],
                        ]
                    })
                    .collect();
                let source = source(96, 80, &pixels);
                let document = Rect::from_xywh(ox, oy, 96. / scale, 80. / scale).unwrap();
                for payload in [
                    SceneObjectPayload::Blur { radius: 3.2 },
                    // Same physical halo as the strong blur below, different weights.
                    SceneObjectPayload::Blur { radius: 24. },
                    SceneObjectPayload::StrongBlur {
                        radius: 8.,
                        seed: 1,
                    },
                ] {
                    let mut object = object(payload);
                    for (x, y, w, h) in [
                        (-4., -2., 24., 20.),
                        (0., 0., 17., 13.),
                        (3.2, 2.5, 17., 13.),
                        (10.5, 7.2, 25., 19.),
                        (52., 43., 28., 21.),
                        (80., 70., 24., 20.),
                        (8., 5., 19., 17.),
                    ] {
                        object.transform.tx = ox + x / scale;
                        object.transform.ty = oy + y / scale;
                        object.local_bounds =
                            Rect::from_xywh(0., 0., w / scale, h / scale).unwrap();
                        let bounds = align(
                            object.global_bounds().intersection(document).unwrap(),
                            scale,
                        );
                        let size = [
                            (bounds.width() * scale).round() as u32,
                            (bounds.height() * scale).round() as u32,
                        ];
                        let expected =
                            effect(&object, &source, document, bounds, scale, size).unwrap();
                        content
                            .prepare(
                                &ctx,
                                std::slice::from_ref(&object),
                                &source,
                                document,
                                scale,
                            )
                            .unwrap();
                        let texture = content.tiles[&object.id].texture.id();
                        let delta = ctx.tex_manager().write().take_delta();
                        let uploaded = delta
                            .set
                            .into_iter()
                            .find(|(id, _)| *id == texture)
                            .unwrap()
                            .1;
                        let egui::ImageData::Color(actual) = uploaded.image;
                        assert_eq!(actual.size, expected.size);
                        assert_eq!(
                            actual.pixels, expected.pixels,
                            "scale {scale}, origin ({ox}, {oy}), area ({x}, {y}, {w}, {h})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn gpu_highlight_requires_an_opaque_source_and_bounded_radius() {
        let doc = Rect::from_xywh(0., 0., 16., 16.).unwrap();
        let mut frame = source(32, 32, &[255; 32 * 32 * 4]);
        let highlight = |radius| {
            object(SceneObjectPayload::BlurHighlight {
                radius,
                corner_radius: 1.,
            })
        };
        assert_eq!(gpu_blur_radius(&[highlight(12.)], &frame, doc), None);
        frame.known_opaque = true;
        assert_eq!(
            gpu_blur_radius(&[highlight(3.), highlight(12.25)], &frame, doc),
            Some(25)
        );
        assert_eq!(gpu_blur_radius(&[highlight(54.)], &frame, doc), None);
        let blur = object(SceneObjectPayload::Blur { radius: 8. });
        assert_eq!(
            gpu_blur_radius(&[highlight(12.), blur], &frame, doc),
            Some(24)
        );
        assert_eq!(gpu_blur_radius(&[], &frame, doc), None);
    }

    #[test]
    fn moving_spotlights_does_not_rebuild_or_upload_screenshot_pixels() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(4 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let source = source(32, 32, &[255; 32 * 32 * 4]);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let mut objects = vec![object(SceneObjectPayload::BlurHighlight {
            radius: 12.,
            corner_radius: 16.,
        })];
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        let _ = ctx.tex_manager().write().take_delta();
        for x in [2., 4., 6.] {
            objects[0].transform.tx = x;
            content
                .prepare(&ctx, &objects, &source, document, 1.)
                .unwrap();
            let delta = ctx.tex_manager().write().take_delta();
            assert!(
                delta.set.is_empty(),
                "moving a clear area uploaded another full screenshot"
            );
        }
    }

    #[test]
    fn dim_strength_and_rounding_changes_upload_no_screenshot_images() {
        let ctx = egui::Context::default();
        let _ = ctx.tex_manager().write().take_delta();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(4 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let source = source(32, 32, &[255; 32 * 32 * 4]);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let mut objects = vec![object(SceneObjectPayload::Highlight {
            opacity: 0.6,
            corner_radius: 16.,
        })];
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        assert!(ctx.tex_manager().write().take_delta().set.is_empty());
        for (opacity, corner_radius) in [(0.3, 16.), (0.3, 0.), (1., 4.)] {
            objects[0].payload = SceneObjectPayload::Highlight {
                opacity,
                corner_radius,
            };
            content
                .prepare(&ctx, &objects, &source, document, 1.)
                .unwrap();
            assert!(ctx.tex_manager().write().take_delta().set.is_empty());
            let shapes = content.shapes(
                egui::TextureId::Managed(999),
                &objects,
                document,
                egui::Rect::from_min_size(Pos2::ZERO, Vec2::splat(32.)),
                egui::Rect::EVERYTHING,
                None,
            );
            assert!(
                shapes
                    .iter()
                    .all(|s| matches!(s.shape, egui::Shape::Mesh(_)))
            );
        }
        content.prepare(&ctx, &[], &source, document, 1.).unwrap();
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn native_privacy_filter_keeps_cross_output_effects_and_the_raster_fringe() {
        let doc = Rect::from_xywh(32., 0., 32., 32.).unwrap();
        let mut blur = object(SceneObjectPayload::Blur { radius: 8. });
        for (x, expected) in [(-2., 0), (-0.5, 1), (1., 1), (63.5, 1), (66., 0)] {
            blur.transform.tx = x;
            let objects = std::slice::from_ref(&blur);
            assert_eq!(privacy_objects(objects, doc, true).count(), expected);
            assert_eq!(privacy_objects(objects, doc, false).count(), 1);
        }
    }

    #[test]
    fn spotlight_cache_flattens_privacy_before_reusing_and_blurring_it() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(4 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let pixels: Vec<_> = (0..32 * 32)
            .flat_map(|i| if i % 2 == 0 { [0, 0, 0, 255] } else { [255; 4] })
            .collect();
        let source = source(32, 32, &pixels);
        let document = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let mut objects = vec![
            object(SceneObjectPayload::StrongPixelate {
                block_size: 32.,
                seed: 0,
            }),
            object(SceneObjectPayload::BlurHighlight {
                radius: 12.,
                corner_radius: 4.,
            }),
        ];
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        let base = content.screenshot_base.as_ref().unwrap();
        content.native_preview = true;
        assert!(!content.opaque_base(&objects));
        let original = base.original.as_ref().unwrap().id();
        let blurred = base.blurred.as_ref().unwrap().id();
        assert_eq!(
            base.original_image.as_ref().unwrap().pixel(5, 5).unwrap(),
            [128, 128, 128, 255]
        );
        let _ = ctx.tex_manager().write().take_delta();
        objects[1].transform.tx = 5.;
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        assert!(ctx.tex_manager().write().take_delta().set.is_empty());
        objects[1].payload = SceneObjectPayload::BlurHighlight {
            radius: 20.,
            corner_radius: 4.,
        };
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        let base = content.screenshot_base.as_ref().unwrap();
        assert_eq!(base.original.as_ref().unwrap().id(), original);
        assert_ne!(base.blurred.as_ref().unwrap().id(), blurred);
        assert_eq!(ctx.tex_manager().write().take_delta().set.len(), 1);
        objects[0].transform.tx = 3.;
        content
            .prepare(&ctx, &objects, &source, document, 1.)
            .unwrap();
        assert_ne!(
            content
                .screenshot_base
                .as_ref()
                .unwrap()
                .original
                .as_ref()
                .unwrap()
                .id(),
            original
        );
        content.prepare(&ctx, &[], &source, document, 1.).unwrap();
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    #[ignore = "opt-in generated screenshot performance probe"]
    fn spotlight_drag_performance_probe() {
        let width = std::env::var("COOKIE_CUTTER_PROBE_WIDTH")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1920);
        let height = width * 9 / 16;
        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                max_texture_side: Some(8192),
                ..Default::default()
            },
            |_| {},
        );
        let pixels = vec![255; width as usize * height as usize * 4];
        let source = source(width, height, &pixels);
        let document = Rect::from_xywh(0., 0., f64::from(width), f64::from(height)).unwrap();
        for payload in [
            SceneObjectPayload::Highlight {
                opacity: 0.6,
                corner_radius: 16.,
            },
            SceneObjectPayload::BlurHighlight {
                radius: 12.,
                corner_radius: 16.,
            },
        ] {
            let budget = cookie_cutter_core::ImageMemoryBudget::new(1024 * 1024 * 1024);
            let mut content = Content::new(budget);
            let mut objects = vec![object(payload)];
            objects[0].local_bounds = Rect::from_xywh(0., 0., 600., 400.).unwrap();
            let start = std::time::Instant::now();
            content
                .prepare(&ctx, &objects, &source, document, 1.)
                .unwrap();
            let initial = start.elapsed();
            let _ = ctx.tex_manager().write().take_delta();
            let start = std::time::Instant::now();
            let mut uploads = 0;
            for x in 0..5 {
                objects[0].transform.tx = f64::from(x) * 10.;
                content
                    .prepare(&ctx, &objects, &source, document, 1.)
                    .unwrap();
                let shapes = content.shapes(
                    egui::TextureId::Managed(999),
                    &objects,
                    document,
                    egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(width as f32, height as f32)),
                    egui::Rect::EVERYTHING,
                    None,
                );
                std::hint::black_box(ctx.tessellate(shapes, 1.));
                uploads += ctx.tex_manager().write().take_delta().set.len();
            }
            eprintln!(
                "SPOTLIGHT_PROBE {:?} {}x{} initial_ms={:.3} drag_mean_ms={:.3} image_uploads={}",
                objects[0].kind(),
                width,
                height,
                initial.as_secs_f64() * 1000.,
                start.elapsed().as_secs_f64() * 200.,
                uploads
            );
        }
    }
    #[test]
    fn aligned_annotation_moves_reuse_texture_without_raster_scratch() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024);
        let mut content = Content::new(budget.clone());
        let source = source(256, 192, &[255; 256 * 192 * 4]);
        let document = Rect::from_xywh(-128., -96., 256., 192.).unwrap();
        let mut object = object(SceneObjectPayload::Rectangle(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: Rgba::RED,
            stroke_width: 2.,
            fill_color: Rgba {
                red: 0.2,
                green: 0.4,
                blue: 0.8,
                alpha: 0.5,
            },
            corner_radius: 6.,
        }));
        object.transform.tx = -100.;
        object.transform.ty = -60.;
        content
            .prepare(&ctx, std::slice::from_ref(&object), &source, document, 1.)
            .unwrap();
        let texture = content.tiles[&object.id].texture.id();
        let _ = ctx.tex_manager().write().take_delta();
        budget.try_set_limit(budget.in_use()).unwrap();
        object.transform.tx += 8.;
        object.transform.ty += 4.;
        content
            .prepare(&ctx, std::slice::from_ref(&object), &source, document, 1.)
            .unwrap();
        assert_eq!(content.tiles[&object.id].texture.id(), texture);
        assert!(ctx.tex_manager().write().take_delta().set.is_empty());
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn moved_annotation_tiles_match_fresh_raster_with_dpi_clipping_and_style_changes() {
        for scale in [1., 1.25, 1.5, 2.] {
            let source = source(320, 240, &[255; 320 * 240 * 4]);
            let document = Rect::from_xywh(-128., -96., 320. / scale, 240. / scale).unwrap();
            let text = TextObject {
                text: "Exact text\nПривет".into(),
                font_family: "DejaVu Sans".into(),
                resolved_faces: vec![],
                font_size: 15.,
                wrap_width: Some(80.),
                alignment: TextAlignment::Left,
                vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
                box_height: Some(60.),
                weight: TextWeight::Normal,
                color: Rgba::RED,
            };
            for payload in [
                SceneObjectPayload::Rectangle(ShapeStyle {
                    shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                    sides: 5.,
                    stroke_color: Rgba::RED,
                    stroke_width: 2.,
                    fill_color: Rgba {
                        red: 0.2,
                        green: 0.4,
                        blue: 0.8,
                        alpha: 0.5,
                    },
                    corner_radius: 6.,
                }),
                SceneObjectPayload::Ellipse(ShapeStyle {
                    shape: cookie_cutter_core::config::ShapeKind::Rectangle,
                    sides: 5.,
                    stroke_color: Rgba::RED,
                    stroke_width: 2.,
                    fill_color: Rgba {
                        red: 0.2,
                        green: 0.4,
                        blue: 0.8,
                        alpha: 0.5,
                    },
                    corner_radius: 6.,
                }),
                SceneObjectPayload::Text(text),
            ] {
                for (dx, dy, restyle) in [
                    (8. / scale, 4. / scale, false),
                    (0.3, 0.2, false),
                    (-60., -25., false),
                    (8., 4., true),
                ] {
                    let ctx = egui::Context::default();
                    let mut content =
                        Content::new(cookie_cutter_core::ImageMemoryBudget::new(16 * 1024 * 1024));
                    let mut object = object(payload.clone());
                    object.local_bounds = Rect::from_xywh(0., 0., 80., 60.).unwrap();
                    object.transform.tx = -100.;
                    object.transform.ty = -60.;
                    content
                        .prepare(
                            &ctx,
                            std::slice::from_ref(&object),
                            &source,
                            document,
                            scale,
                        )
                        .unwrap();
                    let original_id = content.tiles[&object.id].texture.id();
                    let original = ctx
                        .tex_manager()
                        .write()
                        .take_delta()
                        .set
                        .into_iter()
                        .find(|(id, _)| *id == original_id)
                        .unwrap()
                        .1
                        .image;
                    object.transform.tx += dx;
                    object.transform.ty += dy;
                    if restyle {
                        match &mut object.payload {
                            SceneObjectPayload::Rectangle(s) | SceneObjectPayload::Ellipse(s) => {
                                s.stroke_width += 3.
                            }
                            SceneObjectPayload::Text(t) => t.text.push('!'),
                            _ => unreachable!(),
                        }
                    }
                    content
                        .prepare(
                            &ctx,
                            std::slice::from_ref(&object),
                            &source,
                            document,
                            scale,
                        )
                        .unwrap();
                    let tile = &content.tiles[&object.id];
                    let delta = ctx.tex_manager().write().take_delta();
                    let actual = if tile.texture.id() == original_id {
                        original
                    } else {
                        delta
                            .set
                            .into_iter()
                            .find(|(id, _)| *id == tile.texture.id())
                            .unwrap()
                            .1
                            .image
                    };
                    let fresh_ctx = egui::Context::default();
                    let mut fresh =
                        Content::new(cookie_cutter_core::ImageMemoryBudget::new(16 * 1024 * 1024));
                    fresh
                        .prepare(
                            &fresh_ctx,
                            std::slice::from_ref(&object),
                            &source,
                            document,
                            scale,
                        )
                        .unwrap();
                    let fresh_tile = &fresh.tiles[&object.id];
                    let expected = fresh_ctx
                        .tex_manager()
                        .write()
                        .take_delta()
                        .set
                        .into_iter()
                        .find(|(id, _)| *id == fresh_tile.texture.id())
                        .unwrap()
                        .1
                        .image;
                    let egui::ImageData::Color(actual) = actual;
                    let egui::ImageData::Color(expected) = expected;
                    assert_eq!(
                        actual.pixels, expected.pixels,
                        "scale={scale} delta={dx},{dy} restyle={restyle}"
                    );
                    assert_eq!(tile.bounds, fresh_tile.bounds);
                }
            }
        }
    }
    #[test]
    fn preview_revision_is_invalidated_by_direct_export_preparation() {
        let ctx = egui::Context::default();
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024));
        let source = source(96, 64, &[255; 96 * 64 * 4]);
        let doc = Rect::from_xywh(0., 0., 96., 64.).unwrap();
        let mut shape = object(SceneObjectPayload::Rectangle(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: Rgba {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            },
            fill_color: Rgba {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            },
            stroke_width: 0.,
            corner_radius: 0.,
        }));
        let scene = [shape.clone()];
        content
            .prepare_revision(&ctx, &scene, &source, doc, 1., 1, None)
            .unwrap();
        let original = content.tiles[&shape.id].texture.id();
        let _ = ctx.tex_manager().write().take_delta();
        content
            .prepare_revision(&ctx, &scene, &source, doc, 1., 1, None)
            .unwrap();
        assert!(ctx.tex_manager().write().take_delta().set.is_empty());
        if let SceneObjectPayload::Rectangle(style) = &mut shape.payload {
            style.fill_color = Rgba {
                red: 0.,
                green: 0.,
                blue: 1.,
                alpha: 1.,
            };
        }
        content
            .prepare(&ctx, &[shape.clone()], &source, doc, 1.)
            .unwrap();
        let exported = content.tiles[&shape.id].texture.id();
        assert_ne!(exported, original);
        let _ = ctx.tex_manager().write().take_delta();
        content
            .prepare_revision(&ctx, &scene, &source, doc, 1., 1, None)
            .unwrap();
        let id = content.tiles[&shape.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert_eq!(image.pixels[16 * image.size[0] + 16], Color32::RED);
        content
            .prepare_revision(&ctx, &[], &source, doc, 1., 2, None)
            .unwrap();
        assert!(content.tiles.is_empty());
    }

    #[test]
    fn preparation_retries_failed_revisions_and_invalidates_source_scale_and_document() {
        let ctx = egui::Context::default();
        let budget = cookie_cutter_core::ImageMemoryBudget::new(0);
        let mut content = Content::new(budget.clone());
        let first = source(96, 64, &[255; 96 * 64 * 4]);
        let doc = Rect::from_xywh(0., 0., 96., 64.).unwrap();
        let mut effect = object(SceneObjectPayload::Blur { radius: 3. });
        effect.transform.tx = 8.;
        effect.transform.ty = 8.;
        assert!(
            content
                .prepare_revision(&ctx, &[effect.clone()], &first, doc, 1., 5, None)
                .is_err()
        );
        budget.try_set_limit(16 * 1024 * 1024).unwrap();
        content
            .prepare_revision(&ctx, &[effect.clone()], &first, doc, 1., 5, None)
            .unwrap();
        assert!(content.tiles.contains_key(&effect.id));
        let _ = ctx.tex_manager().write().take_delta();
        let second = source(96, 64, &[20, 40, 60, 255].repeat(96 * 64));
        content
            .prepare_revision(&ctx, &[effect.clone()], &second, doc, 1., 5, None)
            .unwrap();
        let id = content.tiles[&effect.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert!(
            image
                .pixels
                .iter()
                .all(|p| *p == Color32::from_rgb(20, 40, 60))
        );
        content
            .prepare_revision(&ctx, &[effect.clone()], &second, doc, 1.25, 5, None)
            .unwrap();
        let id = content.tiles[&effect.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert_eq!(image.size, [40, 40]);
        let cropped = Rect::from_xywh(16., 0., 96., 64.).unwrap();
        content
            .prepare_revision(&ctx, &[effect.clone()], &second, cropped, 1.25, 5, None)
            .unwrap();
        let id = content.tiles[&effect.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert_eq!(image.size, [30, 40]);
    }

    #[test]
    fn eraser_index_preserves_order_and_removes_invisible_tiles() {
        let ctx = egui::Context::default();
        let mut content = Content::new(cookie_cutter_core::ImageMemoryBudget::new(8 * 1024 * 1024));
        let frame = source(32, 32, &[255; 32 * 32 * 4]);
        let doc = Rect::from_xywh(0., 0., 32., 32.).unwrap();
        let mut shape = object(SceneObjectPayload::Rectangle(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: Rgba {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            },
            fill_color: Rgba {
                red: 1.,
                green: 0.,
                blue: 0.,
                alpha: 1.,
            },
            stroke_width: 0.,
            corner_radius: 0.,
        }));
        let eraser = object(SceneObjectPayload::Eraser {
            samples: vec![
                StrokeSample {
                    position: Point::new(16., 0.),
                    pressure: 1.,
                    opacity: 1.,
                },
                StrokeSample {
                    position: Point::new(16., 32.),
                    pressure: 1.,
                    opacity: 1.,
                },
            ],
            width: 10.,
            hardness: 1.,
        });
        content
            .prepare(&ctx, &[shape.clone(), eraser.clone()], &frame, doc, 1.)
            .unwrap();
        let id = content.tiles[&shape.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert_eq!(image.pixels[16 * 32 + 16].a(), 0);
        content
            .prepare(&ctx, &[eraser.clone(), shape.clone()], &frame, doc, 1.)
            .unwrap();
        let id = content.tiles[&shape.id].texture.id();
        let egui::ImageData::Color(image) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(t, _)| *t == id)
            .unwrap()
            .1
            .image;
        assert_eq!(image.pixels[16 * 32 + 16], Color32::RED);
        shape.visible = false;
        content
            .prepare(&ctx, &[eraser, shape.clone()], &frame, doc, 1.)
            .unwrap();
        assert!(!content.tiles.contains_key(&shape.id));
    }
}
