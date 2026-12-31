#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use crate::pipeline::PixelBounds;
use crate::reference::RenderCancellation;
use crate::{Image, RenderError};
use cookie_cutter_core::scene::SceneObjectPayload;
use cookie_cutter_core::{
    Affine, CoreError, EditorDocument, ExportPlan, GlobalLogical, Local, Point, Rect, SceneObject,
};
use std::ops::Range;

/// The union of rounded clear areas, evaluated by scanline rather than per pixel.
/// The same pixel-center coverage drives CPU exports and the editor's GPU meshes.
#[derive(Debug)]
pub struct SpotlightMask {
    regions: Vec<Region>,
}
#[derive(Debug)]
struct Region {
    inverse: Affine<GlobalLogical, Local>,
    bounds: Rect<Local>,
    rx: f64,
    ry: f64,
    rectangles: Vec<[Point<GlobalLogical>; 4]>,
    centers: Vec<Point<GlobalLogical>>,
    ellipse: (f64, f64, f64),
    global: Rect<GlobalLogical>,
}
impl SpotlightMask {
    /// Prepares visible clear areas; transforms and corner scaling are computed once.
    ///
    /// # Errors
    /// Returns invalid geometry or singular transform errors.
    pub fn new(objects: &[SceneObject]) -> Result<Self, CoreError> {
        let mut regions = Vec::new();
        for object in objects.iter().filter(|o| o.visible) {
            let (SceneObjectPayload::Highlight {
                corner_radius: radius,
                ..
            }
            | SceneObjectPayload::BlurHighlight {
                corner_radius: radius,
                ..
            }) = object.payload
            else {
                continue;
            };
            object.validate(usize::MAX)?;
            let b = object.local_bounds;
            let t = object.transform;
            let rx = (radius / t.xx.hypot(t.yx).max(f64::EPSILON)).min(b.width() / 2.);
            let ry = (radius / t.xy.hypot(t.yy).max(f64::EPSILON)).min(b.height() / 2.);
            let mut rectangles = Vec::new();
            let mut centers = Vec::new();
            let mut rectangle = |x0, y0, x1, y1| {
                if x1 > x0 && y1 > y0 {
                    rectangles.push(
                        [
                            Point::new(x0, y0),
                            Point::new(x1, y0),
                            Point::new(x1, y1),
                            Point::new(x0, y1),
                        ]
                        .map(|p| t.transform_point(p)),
                    );
                }
            };
            if rx <= 0. || ry <= 0. {
                rectangle(b.min.x, b.min.y, b.max.x, b.max.y);
            } else {
                rectangle(b.min.x + rx, b.min.y, b.max.x - rx, b.max.y);
                rectangle(b.min.x, b.min.y + ry, b.max.x, b.max.y - ry);
                for x in [b.min.x + rx, b.max.x - rx] {
                    for y in [b.min.y + ry, b.max.y - ry] {
                        centers.push(t.transform_point(Point::new(x, y)));
                    }
                }
            }
            let qxx = (t.xx * rx).powi(2) + (t.xy * ry).powi(2);
            let qyy = (t.yx * rx).powi(2) + (t.yy * ry).powi(2);
            let qxy = t.xx * t.yx * rx * rx + t.xy * t.yy * ry * ry;
            regions.push(Region {
                inverse: t.inverse()?,
                bounds: b,
                rx,
                ry,
                rectangles,
                centers,
                ellipse: (qxx, qyy, qxy),
                global: object.global_bounds(),
            });
        }
        Ok(Self { regions })
    }

    /// Replaces `spans` with disjoint pixel ranges of the clear-area union on a row.
    /// `origin` is the aligned global x coordinate of pixel zero; `y` is its row center.
    #[allow(clippy::float_cmp)] // Equal endpoint y values identify exactly horizontal edges.
    pub fn clear_spans(
        &self,
        y: f64,
        origin: f64,
        scale: f64,
        width: u32,
        spans: &mut Vec<Range<u32>>,
    ) {
        spans.clear();
        for region in &self.regions {
            if y < region.global.min.y || y >= region.global.max.y {
                continue;
            }
            let mut left = f64::INFINITY;
            let mut right = f64::NEG_INFINITY;
            for rectangle in &region.rectangles {
                for i in 0..4 {
                    let a = rectangle[i];
                    let b = rectangle[(i + 1) % 4];
                    if y < a.y.min(b.y) || y > a.y.max(b.y) {
                        continue;
                    }
                    if a.y == b.y {
                        left = left.min(a.x.min(b.x));
                        right = right.max(a.x.max(b.x));
                    } else {
                        let x = a.x + (y - a.y) * (b.x - a.x) / (b.y - a.y);
                        left = left.min(x);
                        right = right.max(x);
                    }
                }
            }
            let (qxx, qyy, qxy) = region.ellipse;
            for center in &region.centers {
                let dy = y - center.y;
                let fraction = 1. - dy * dy / qyy;
                if fraction < 0. {
                    continue;
                }
                let middle = center.x + qxy / qyy * dy;
                let half = ((qxx - qxy * qxy / qyy).max(0.) * fraction).sqrt();
                left = left.min(middle - half);
                right = right.max(middle + half);
            }
            if left > right {
                continue;
            }
            let mut start = ((left - origin) * scale - 0.5)
                .ceil()
                .clamp(0., f64::from(width)) as u32;
            let mut end =
                (((right - origin) * scale - 0.5).floor() + 1.).clamp(0., f64::from(width)) as u32;
            // Analytic edges can round across an exact pixel-center tie. Include
            // neighboring candidates before trimming with authoritative coverage.
            start = start.saturating_sub(1);
            end = end.saturating_add(1).min(width);
            // Correct boundary ties using the authoritative half-open local bounds.
            while start < end
                && !region.contains(Point::new(origin + (f64::from(start) + 0.5) / scale, y))
            {
                start += 1;
            }
            while start < end
                && !region.contains(Point::new(origin + (f64::from(end) - 0.5) / scale, y))
            {
                end -= 1;
            }
            if start < end {
                spans.push(start..end);
            }
        }
        spans.sort_unstable_by_key(|span| span.start);
        let mut count = 0;
        for i in 0..spans.len() {
            if count > 0 && spans[i].start <= spans[count - 1].end {
                spans[count - 1].end = spans[count - 1].end.max(spans[i].end);
            } else {
                spans[count] = spans[i].clone();
                count += 1;
            }
        }
        spans.truncate(count);
    }
}
impl Region {
    fn contains(&self, point: Point<GlobalLogical>) -> bool {
        let p = self.inverse.transform_point(point);
        if !self.bounds.contains(p) {
            return false;
        }
        if self.rx <= 0. || self.ry <= 0. {
            return true;
        }
        let x =
            p.x.clamp(self.bounds.min.x + self.rx, self.bounds.max.x - self.rx);
        let y =
            p.y.clamp(self.bounds.min.y + self.ry, self.bounds.max.y - self.ry);
        ((p.x - x) / self.rx).powi(2) + ((p.y - y) / self.ry).powi(2) <= 1.
    }
}

/// Blurs an already-flattened screenshot, retaining its exact capture alpha.
/// This result is independent of clear-area geometry and can be cached.
///
/// # Errors
/// Returns invalid blur footprint, image allocation, or cancellation errors.
pub fn blur_highlight_image_cancellable(
    source: &Image,
    radius: u32,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Image, RenderError> {
    if radius > u32::MAX / 2 {
        return Err(RenderError::EffectFootprint);
    }
    let cancellation = RenderCancellation::new(cancel);
    let mut result = crate::smooth::region(
        source,
        radius,
        PixelBounds {
            min_x: 0,
            min_y: 0,
            max_x: source.width(),
            max_y: source.height(),
        },
        &cancellation,
    )?;
    let row_bytes = source.width() as usize * 4;
    for (original, output) in source
        .as_rgba()
        .chunks_exact(row_bytes)
        .zip(result.as_rgba_mut().chunks_exact_mut(row_bytes))
    {
        cancellation.checkpoint()?;
        for (original, output) in original.chunks_exact(4).zip(output.chunks_exact_mut(4)) {
            output[3] = original[3];
            if original[3] == 0 {
                output[..3].fill(0);
            }
        }
    }
    Ok(result)
}

pub(crate) fn settings(objects: &[SceneObject]) -> (f64, f64) {
    let mut opacity = 0.0_f64;
    let mut radius = 0.0_f64;
    for object in objects.iter().filter(|o| o.visible) {
        match object.payload {
            SceneObjectPayload::Highlight {
                opacity: amount, ..
            } => opacity = opacity.max(amount),
            SceneObjectPayload::BlurHighlight { radius: amount, .. } => radius = radius.max(amount),
            _ => {}
        }
    }
    (opacity, radius)
}

fn dim_lut(opacity: f64) -> [u8; 256] {
    std::array::from_fn(|i| (i as f64 * (1. - opacity)).round() as u8)
}

/// Keep the outside of the spotlight independent of its moving clear areas.
pub(crate) fn background(
    plan: &ExportPlan,
    source: &Image,
    (opacity, radius): (f64, f64),
) -> Result<Image, RenderError> {
    let mut image = if radius > 0. {
        blur_highlight_image_cancellable(
            source,
            crate::effects::effect_radius_pixels(plan, radius)?,
            &crate::reference::NEVER_CANCELLED,
        )?
    } else {
        source.clone()
    };
    if opacity > 0. {
        let lut = dim_lut(opacity);
        for pixel in image.as_rgba_mut().as_chunks_mut::<4>().0 {
            for channel in &mut pixel[..3] {
                *channel = lut[usize::from(*channel)];
            }
        }
    }
    Ok(image)
}

pub(crate) fn apply(
    plan: &ExportPlan,
    document: &EditorDocument,
    target: &mut Image,
    cancel: &RenderCancellation<'_>,
) -> Result<(), RenderError> {
    let (opacity, radius) = settings(&document.scene_objects);
    if opacity == 0. && radius == 0. {
        return Ok(());
    }
    let mask = SpotlightMask::new(&document.scene_objects).map_err(RenderError::Core)?;
    let blurred = if radius > 0. {
        Some(crate::smooth::region(
            target,
            crate::effects::effect_radius_pixels(plan, radius)?,
            PixelBounds {
                min_x: 0,
                min_y: 0,
                max_x: plan.width,
                max_y: plan.height,
            },
            cancel,
        )?)
    } else {
        None
    };
    let lut = dim_lut(opacity);
    let scale = plan.export_scale();
    let origin = plan.bounds_eps.min_x as f64 / scale;
    let mut spans = Vec::new();
    let row_bytes = plan.width as usize * 4;
    for (y, row) in target.as_rgba_mut().chunks_exact_mut(row_bytes).enumerate() {
        cancel.checkpoint()?;
        mask.clear_spans(
            (plan.bounds_eps.min_y as f64 + y as f64 + 0.5) / scale,
            origin,
            scale,
            plan.width,
            &mut spans,
        );
        let mut start = 0;
        for span in spans
            .iter()
            .cloned()
            .chain(std::iter::once(plan.width..plan.width))
        {
            for x in start..span.start {
                if x % 256 == 0 {
                    cancel.checkpoint()?;
                }
                let offset = x as usize * 4;
                let pixel = &mut row[offset..offset + 4];
                if pixel[3] == 0 {
                    continue;
                }
                if let Some(blurred) = &blurred {
                    let input =
                        &blurred.as_rgba()[y * row_bytes + offset..y * row_bytes + offset + 3];
                    pixel[..3].copy_from_slice(input);
                }
                for channel in &mut pixel[..3] {
                    *channel = lut[usize::from(*channel)];
                }
            }
            start = span.end;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sheared_corner_boundary_ties_keep_neighbor_pixel_centers() {
        let object = SceneObject::new(
            Affine::new(
                0.883_883_476_483_184_4,
                -1.131_370_849_898_475_8,
                0.883_883_476_483_184_3,
                1.697_056_274_847_714_3,
                0.,
                0.,
            ),
            Rect::from_xywh(0., 0., 8., 30.).unwrap(),
            SceneObjectPayload::Highlight {
                opacity: 0.6,
                corner_radius: 4.,
            },
        )
        .unwrap();
        let mask = SpotlightMask::new(&[object]).unwrap();
        let mut spans = Vec::new();
        mask.clear_spans(9.6, -50., 1.25, 300, &mut spans);
        for x in 0..300 {
            let point = Point::new(-50. + (f64::from(x) + 0.5) / 1.25, 9.6);
            assert_eq!(
                spans.iter().any(|r| r.contains(&x)),
                mask.regions[0].contains(point),
                "pixel{x}, spans{spans:?}"
            );
        }
    }

    #[test]
    fn scanlines_match_pixel_centers_for_rotated_scaled_rounded_area_unions() {
        for angle in [0_f64, 0.2, std::f64::consts::FRAC_PI_4, 1.5, 2.7] {
            for radius in [0., 4., 16., 500.] {
                let objects: Vec<_> = [(angle, 16.2), (-angle, 35.7)]
                    .into_iter()
                    .map(|(angle, x)| {
                        SceneObject::new(
                            Affine::new(
                                angle.cos() * 1.7,
                                -angle.sin() * 0.8,
                                angle.sin() * 1.7,
                                angle.cos() * 0.8,
                                x,
                                24.3,
                            ),
                            Rect::from_xywh(-3., -2., 30., 20.).unwrap(),
                            SceneObjectPayload::Highlight {
                                opacity: 0.6,
                                corner_radius: radius,
                            },
                        )
                        .unwrap()
                    })
                    .collect();
                let mask = SpotlightMask::new(&objects).unwrap();
                for scale in [1., 1.25, 2.] {
                    let mut spans = Vec::new();
                    for y in 0..120 {
                        let gy = -20.25 + (f64::from(y) + 0.5) / scale;
                        mask.clear_spans(gy, -30.5, scale, 160, &mut spans);
                        for x in 0..160 {
                            let gx = -30.5 + (f64::from(x) + 0.5) / scale;
                            let expected =
                                mask.regions.iter().any(|r| r.contains(Point::new(gx, gy)));
                            assert_eq!(
                                spans.iter().any(|s| s.contains(&x)),
                                expected,
                                "angle={angle} radius={radius} scale={scale} ({gx},{gy})"
                            );
                        }
                    }
                }
            }
        }
    }
}
