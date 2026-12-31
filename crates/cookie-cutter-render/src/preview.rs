//! Incremental preview for a native, one-to-one desktop capture. Export keeps
//! using the reference renderer and the user's actual (possibly disjoint) mask.
use std::sync::Arc;

use cookie_cutter_core::{
    CaptureRegion, EditorDocument, ExportPlan, ExportPlanner, GlobalLogical, Point, Rect,
    SceneObject,
    config::{LimitsConfig, ShapeKind},
    scene::{SceneObjectPayload as Payload, StrokeSample},
};

use crate::{
    CapturedOutput, Image, RenderError, annotations, effects,
    pipeline::{self, Raster, pixel_bounds, transform_max_scale},
    reference::{NEVER_CANCELLED, RenderCancellation, text_budget},
};

pub use crate::pipeline::PixelBounds;

/// Make a display-only patch opaque over a matte. The retained preview can
/// then be copied directly into a native buffer without per-frame blending.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a normalized weighted mean of two bytes fits in one byte"
)]
pub fn flatten(image: &mut Image, matte: [u8; 3]) {
    if image.known_opaque() {
        return;
    }
    for pixel in image.as_rgba_mut().as_chunks_mut::<4>().0 {
        let a = u16::from(pixel[3]);
        if a < 255 {
            for (channel, background) in pixel[..3].iter_mut().zip(matte) {
                *channel = ((u16::from(*channel) * a + u16::from(background) * (255 - a) + 127)
                    / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
}

#[derive(Debug)]
pub struct Preview {
    capture: Arc<CapturedOutput>,
    plan: ExportPlan,
    text_bytes: u64,
    // Only needed for effects that sample other filters or the entire desktop.
    flattened: Option<Image>,
    background: Option<Image>,
}

impl Preview {
    /// Plan and validate the desktop mask once per editing session.
    ///
    /// # Errors
    /// Rejects a non-native capture or a plan over the configured memory limit.
    pub fn new(capture: Arc<CapturedOutput>, limits: &LimitsConfig) -> Result<Self, RenderError> {
        let plan = ExportPlanner::new(limits).plan(
            &[CaptureRegion::new(capture.snapshot.logical_rect)?],
            std::slice::from_ref(&capture.snapshot),
        )?;
        if !pipeline::is_native_capture(&plan, &capture) {
            return Err(RenderError::InvalidPlan(
                "preview needs a native-pixel desktop",
            ));
        }
        let text_bytes = text_budget(&plan, limits.maximum_image_memory_bytes())?;
        Ok(Self {
            capture,
            plan,
            text_bytes,
            flattened: None,
            background: None,
        })
    }

    #[must_use]
    pub fn full(&self) -> PixelBounds {
        PixelBounds::full(&self.plan)
    }

    /// Conservative bounds for culling only. Stroke caps and arrow heads can
    /// extend well beyond the object's logical rectangle.
    #[must_use]
    pub fn bounds(&self, object: &SceneObject) -> Option<PixelBounds> {
        if !object.visible {
            return None;
        }
        if spotlight(object) {
            return Some(self.full());
        }
        let padding = match &object.payload {
            Payload::Eraser { width, .. } => *width,
            other => annotations::annotation_padding(other),
        };
        pixel_bounds(
            &self.plan,
            object.global_bounds(),
            padding * transform_max_scale(object).max(1.) + 1.,
        )
    }

    /// Invalidate both sides of every change, including removal, reordering,
    /// transforms, visibility changes and the live object being cancelled.
    ///
    /// # Errors
    /// Propagates invalid scene geometry before changing the displayed image.
    pub fn damage(
        &mut self,
        old: &[SceneObject],
        doc: &EditorDocument,
    ) -> Result<Vec<PixelBounds>, RenderError> {
        let new = &doc.scene_objects;
        let mut changed = None;
        let mut total = None;
        let mut base_changed = false;
        let mut strong_changed = false;
        let mut count = 0;
        for index in 0..old.len().max(new.len()) {
            let before = old.get(index).filter(|o| o.visible);
            let after = new.get(index).filter(|o| o.visible);
            if before == after {
                continue;
            }
            if let Some(obj) = after {
                obj.validate(usize::MAX)?;
            }
            changed = before.zip(after);
            count += 1;
            for obj in before.into_iter().chain(after) {
                base_changed |= filter(obj);
                strong_changed |= strong(obj);
                if let Some(rect) = self.bounds(obj) {
                    total = Some(total.map_or(rect, |prior: PixelBounds| prior.union(rect)));
                }
            }
        }
        // Smart Censor samples outside its own bounds, so it needs the fully
        // masked atlas. Never reuse it as the clear source (or vice versa).
        let censor = |objects: &[SceneObject]| {
            objects
                .iter()
                .any(|o| o.visible && matches!(o.payload, Payload::SmartCensor))
        };
        if censor(old) != censor(new) {
            self.flattened = None;
            self.background = None;
        }
        if count == 1
            && let Some((a, b)) = changed
            && spotlight(a)
            && spotlight(b)
            && !censor(new)
            && crate::spotlight::settings(old) == crate::spotlight::settings(new)
        {
            // Only the clear mask moved. Keep both the filtered source and
            // the dimmed/blurred background, even for rotated highlights.
            total = pixel_bounds(
                &self.plan,
                a.global_bounds().union_bounds(b.global_bounds()),
                1.,
            );
            base_changed = false;
        }
        if base_changed {
            self.background = None;
            self.flattened = None;
            // One change can affect samples outside its own mask. In particular
            // ordinary filters must never sample the original under a strong one.
            if new.iter().filter(|o| o.visible).any(|o| {
                spotlight(o)
                    || matches!(o.payload, Payload::SmartCensor)
                    || (strong_changed && ordinary(o))
            }) {
                return Ok(vec![self.full()]);
            }
        }
        let Some(total) = total else {
            return Ok(Vec::new());
        };
        if count == 1
            && let Some((a, b)) = changed
        {
            if let Some((old_tail, new_tail, radius)) = changed_stroke(a, b) {
                let mut min = old_tail[0].position;
                let mut max = min;
                for s in old_tail.iter().chain(new_tail) {
                    min.x = min.x.min(s.position.x);
                    min.y = min.y.min(s.position.y);
                    max.x = max.x.max(s.position.x);
                    max.y = max.y.max(s.position.y);
                }
                min.x -= radius;
                min.y -= radius;
                max.x += radius;
                max.y += radius;
                let tail_bounds = b
                    .transform
                    .transform_rect_bounds(Rect::from_min_max(min, max)?);
                return Ok(pixel_bounds(&self.plan, tail_bounds, 1.)
                    .into_iter()
                    .collect());
            }
            if let Some(inner) = unchanged_interior(a, b) {
                let (left, top, right, bottom) =
                    pipeline::unclamped_pixel_bounds(&self.plan, inner);
                // Drop only pixels strictly inside both silhouettes.
                let keep = PixelBounds {
                    min_x: clipped(left.saturating_add(1)),
                    min_y: clipped(top.saturating_add(1)),
                    max_x: clipped(right.saturating_sub(1)),
                    max_y: clipped(bottom.saturating_sub(1)),
                };
                if let Some(keep) = total.intersection(keep) {
                    return Ok(total.excluding(keep));
                }
            }
        }
        Ok(vec![total])
    }

    /// Render one changed rectangle with the same samples, masks and eraser
    /// ordering as export. Used by the software host and unsupported GPU tools.
    ///
    /// # Errors
    /// Rejects invalid bounds or an unsupported image or effect footprint.
    pub fn render(
        &mut self,
        doc: &EditorDocument,
        bounds: PixelBounds,
    ) -> Result<Image, RenderError> {
        if bounds.intersection(self.full()) != Some(bounds) {
            return Err(RenderError::InvalidPlan(
                "preview rectangle outside desktop",
            ));
        }
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let visible = || doc.scene_objects.iter().filter(|o| o.visible);
        let has_strong = visible().any(strong);
        let has_ordinary = visible().any(ordinary);
        let has_censor = visible().any(|o| matches!(o.payload, Payload::SmartCensor));
        let has_spotlight = visible().any(spotlight);
        let needs_atlas = (has_strong && has_ordinary)
            || (has_spotlight && (has_strong || has_ordinary || has_censor))
            || (has_censor && (has_strong || has_ordinary || !self.capture.image.known_opaque()));
        let source = if needs_atlas {
            if self.flattened.is_none() {
                let captures = std::slice::from_ref(self.capture.as_ref());
                self.flattened = Some(if has_censor {
                    pipeline::render_screenshot_base_cancellable(
                        &self.plan,
                        captures,
                        doc,
                        &NEVER_CANCELLED,
                    )?
                } else {
                    pipeline::render_filtered_base(&self.plan, captures, doc, &cancel)?
                });
            }
            self.flattened
                .as_ref()
                .ok_or(RenderError::InvalidPlan("missing effect atlas"))?
        } else {
            &self.capture.image
        };
        let mut image = Image::transparent(bounds.width(), bounds.height())?;
        if has_spotlight && !has_censor {
            if self.background.is_none() {
                self.background = Some(crate::spotlight::background(
                    &self.plan,
                    source,
                    crate::spotlight::settings(&doc.scene_objects),
                )?);
            }
            let background = self
                .background
                .as_ref()
                .ok_or(RenderError::InvalidPlan("missing spotlight background"))?;
            spotlight_patch(
                source,
                background,
                &doc.scene_objects,
                self.capture.snapshot.logical_rect.min,
                bounds,
                &mut image,
            )?;
        } else {
            copy_rect(
                source,
                [bounds.min_x, bounds.min_y],
                &mut image,
                [0, 0],
                bounds.width(),
                bounds.height(),
            );
        }
        let mut target = Raster {
            image: &mut image,
            bounds,
        };
        if !needs_atlas && !has_spotlight {
            if has_strong {
                effects::apply_strong_effects(&self.plan, doc, source, &mut target, &cancel)?;
            } else if has_ordinary {
                effects::apply_ordinary_effects(&self.plan, doc, source, &mut target, &cancel)?;
            }
        }
        if visible().any(|o| !filter(o)) {
            let layer = annotations::render_annotation_window(
                &self.plan,
                doc,
                source,
                self.text_bytes,
                &cancel,
                bounds,
            )?;
            pipeline::composite_image(&mut image, &layer, &cancel)?;
        }
        pipeline::zero_transparent_rgb(&mut image, &cancel)?;
        Ok(image)
    }
}

fn spotlight_patch(
    source: &Image,
    background: &Image,
    objects: &[SceneObject],
    origin: Point<GlobalLogical>,
    bounds: PixelBounds,
    image: &mut Image,
) -> Result<(), RenderError> {
    let mask = crate::SpotlightMask::new(objects)?;
    copy_rect(
        background,
        [bounds.min_x, bounds.min_y],
        image,
        [0, 0],
        bounds.width(),
        bounds.height(),
    );
    let mut spans = Vec::new();
    for y in bounds.min_y..bounds.max_y {
        mask.clear_spans(
            origin.y + f64::from(y) + 0.5,
            origin.x,
            1.,
            source.width(),
            &mut spans,
        );
        for span in &spans {
            let start = span.start.max(bounds.min_x);
            let end = span.end.min(bounds.max_x);
            if start < end {
                copy_rect(
                    source,
                    [start, y],
                    image,
                    [start - bounds.min_x, y - bounds.min_y],
                    end - start,
                    1,
                );
            }
        }
    }
    Ok(())
}

fn clipped(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

pub(crate) fn copy_rect(
    src: &Image,
    [sx, sy]: [u32; 2],
    dest: &mut Image,
    [dx, dy]: [u32; 2],
    w: u32,
    h: u32,
) {
    let (sw, dw) = (src.width() as usize, dest.width() as usize);
    let pixels = dest.as_rgba_mut();
    for row in 0..h {
        let i = ((sy + row) as usize * sw + sx as usize) * 4;
        let j = ((dy + row) as usize * dw + dx as usize) * 4;
        pixels[j..j + w as usize * 4].copy_from_slice(&src.as_rgba()[i..i + w as usize * 4]);
    }
}

impl PixelBounds {
    /// Insert a fully composed preview patch into the retained software image.
    ///
    /// # Errors
    /// Rejects a mismatched patch or destination before writing any pixels.
    pub fn blit(self, src: &Image, dest: &mut Image) -> Result<(), RenderError> {
        if (self.width(), self.height()) != (src.width(), src.height())
            || self.max_x > dest.width()
            || self.max_y > dest.height()
        {
            return Err(RenderError::InvalidPlan("invalid preview patch"));
        }
        copy_rect(
            src,
            [0, 0],
            dest,
            [self.min_x, self.min_y],
            self.width(),
            self.height(),
        );
        Ok(())
    }

    pub(crate) fn union(self, b: Self) -> Self {
        Self {
            min_x: self.min_x.min(b.min_x),
            min_y: self.min_y.min(b.min_y),
            max_x: self.max_x.max(b.max_x),
            max_y: self.max_y.max(b.max_y),
        }
    }

    fn excluding(self, interior: Self) -> Vec<Self> {
        let band = Self {
            min_y: interior.min_y,
            max_y: interior.max_y,
            ..self
        };
        [
            Self {
                max_y: interior.min_y,
                ..self
            },
            Self {
                min_y: interior.max_y,
                ..self
            },
            Self {
                max_x: interior.min_x,
                ..band
            },
            Self {
                min_x: interior.max_x,
                ..band
            },
        ]
        .into_iter()
        .filter(|p| p.width() > 0 && p.height() > 0)
        .collect()
    }
}

fn spotlight(o: &SceneObject) -> bool {
    matches!(
        o.payload,
        Payload::Highlight { .. } | Payload::BlurHighlight { .. }
    )
}

pub(crate) fn ordinary(o: &SceneObject) -> bool {
    matches!(o.payload, Payload::Blur { .. } | Payload::Pixelate { .. })
}

pub(crate) fn strong(o: &SceneObject) -> bool {
    matches!(
        o.payload,
        Payload::StrongBlur { .. } | Payload::StrongPixelate { .. }
    )
}

pub(crate) fn filter(o: &SceneObject) -> bool {
    ordinary(o) || strong(o) || spotlight(o)
}

#[allow(
    clippy::float_cmp,
    reason = "cache reuse requires identical style parameters"
)]
fn changed_stroke<'a>(
    a: &'a SceneObject,
    b: &'a SceneObject,
) -> Option<(&'a [StrokeSample], &'a [StrokeSample], f64)> {
    if a.transform != b.transform {
        return None;
    }
    let (before, after, width) = match (&a.payload, &b.payload) {
        (Payload::Pencil(a), Payload::Pencil(b))
            if a.width == b.width && a.color == b.color && a.cap == b.cap =>
        {
            (&a.samples, &b.samples, b.width)
        }
        (Payload::Brush(a), Payload::Brush(b))
            if a.size == b.size && a.color == b.color && a.hardness == b.hardness =>
        {
            (&a.samples, &b.samples, b.size)
        }
        (
            Payload::Eraser {
                samples: a,
                width: wa,
                hardness: ha,
            },
            Payload::Eraser {
                samples: b,
                width: wb,
                hardness: hb,
            },
        ) if wa == wb && ha == hb => (a, b, *wb),
        _ => return None,
    };
    // Input coalescing may replace the final sample instead of appending.
    // Repaint both tails from the last shared endpoint, including self-crossings.
    let common = before.iter().zip(after).take_while(|(l, r)| l == r).count();
    if common == 0 || (common == before.len() && common == after.len()) {
        return None;
    }
    Some((&before[common - 1..], &after[common - 1..], width * 0.5))
}

fn unchanged_interior(a: &SceneObject, b: &SceneObject) -> Option<Rect<GlobalLogical>> {
    if a.payload != b.payload
        || [a, b]
            .iter()
            .any(|o| o.transform.xy != 0. || o.transform.yx != 0.)
    {
        return None;
    }
    let pad = match &b.payload {
        Payload::Highlight { corner_radius, .. } | Payload::BlurHighlight { corner_radius, .. } => {
            *corner_radius
        }
        Payload::Blur { .. } | Payload::StrongBlur { .. } => 0.,
        Payload::Pixelate { .. } | Payload::StrongPixelate { .. } if a.transform == b.transform => {
            0.
        }
        Payload::Rectangle(style) if style.shape == ShapeKind::Rectangle => {
            style.stroke_width.max(style.corner_radius)
        }
        _ => return None,
    };
    let common = a.global_bounds().intersection(b.global_bounds())?;
    Rect::from_min_max(
        Point::new(common.min.x + pad, common.min.y + pad),
        Point::new(common.max.x - pad, common.max.y - pad),
    )
    .ok()
}
