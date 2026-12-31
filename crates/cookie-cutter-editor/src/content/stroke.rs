//! Incremental native-resolution preview of the topmost freehand stroke.
use super::*;
use cookie_cutter_core::ImageMemoryReservation;
use std::{collections::BTreeMap, sync::Arc};

type Bounds = Rect<GlobalLogical>;
const SIDE: usize = 96;

struct Page {
    bounds: Bounds,
    raster: Bounds,
    texture: Option<egui::TextureHandle>,
    preview: Option<Arc<PreviewMask>>,
}

struct PreviewMask {
    coverage: Coverage,
    _memory: ImageMemoryReservation,
}

pub(super) struct Stroke {
    pub(super) object: SceneObject,
    pages: BTreeMap<(u32, u32), Page>,
    _memory: ImageMemoryReservation,
    raw: Option<Coverage>,
    bounds: Bounds,
}

fn pen(object: &SceneObject) -> Option<(&[StrokeSample], f64, f64, Rgba)> {
    match &object.payload {
        SceneObjectPayload::Brush(p) => Some((&p.samples, p.size, p.hardness, p.color)),
        SceneObjectPayload::Pencil(p) => Some((&p.samples, p.width, 1., p.color)),
        _ => None,
    }
}

fn path(object: &SceneObject) -> Option<(&[StrokeSample], f64)> {
    match &object.payload {
        SceneObjectPayload::Eraser { samples, width, .. } => Some((samples, *width)),
        _ => pen(object).map(|(samples, width, ..)| (samples, width)),
    }
}

pub(crate) fn stroke_tip(object: &SceneObject) -> Option<Point<GlobalLogical>> {
    let (samples, ..) = path(object)?;
    Some(object.transform.transform_point(samples.last()?.position))
}

struct Coverage {
    bytes: cairo::ImageSurfaceDataOwned,
    stride: usize,
    channels: usize,
    bounds: Bounds,
}

impl Coverage {
    fn draw(
        object: &SceneObject,
        source: &SourceFrame,
        document: Bounds,
        bounds: Bounds,
    ) -> Result<Self> {
        let size = [bounds.width() as u32, bounds.height() as u32];
        let surface = match &object.payload {
            SceneObjectPayload::Brush(b) => {
                let mask = cairo::ImageSurface::create(
                    cairo::Format::A8,
                    size[0].try_into()?,
                    size[1].try_into()?,
                )?;
                let context = cairo::Context::new(&mask)?;
                draw_polyline(
                    &context,
                    object,
                    &b.samples,
                    b.size,
                    Rgba {
                        red: 1.,
                        green: 1.,
                        blue: 1.,
                        alpha: 1.,
                    },
                    bounds,
                );
                context.status()?;
                mask
            }
            _ => draw_surface(object, &[], source, document, bounds, 1., size)?,
        };
        Ok(Coverage {
            channels: if matches!(object.payload, SceneObjectPayload::Brush(_)) {
                1
            } else {
                4
            },
            stride: surface.stride() as usize,
            bytes: surface.take_data()?,
            bounds,
        })
    }

    fn rows(&self, rect: Bounds) -> impl Iterator<Item = &[u8]> {
        let x = (rect.min.x - self.bounds.min.x) as usize * self.channels;
        let y = (rect.min.y - self.bounds.min.y) as usize;
        self.bytes
            .chunks_exact(self.stride)
            .skip(y)
            .take(rect.height() as usize)
            .map(move |row| &row[x..x + rect.width() as usize * self.channels])
    }
}

// Include both sides of a replaced tail, its join, round caps and feather.
// The controller can straighten a line, replace a sample or decimate the path.
pub(super) fn tail_area(old: &SceneObject, new: &SceneObject) -> Option<Bounds> {
    if old.transform != new.transform || old.id != new.id {
        return None;
    }
    let (before, ..) = path(old)?;
    let (after, width) = path(new)?;
    let common = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let start = common.checked_sub(1)?;
    let mut points = before[start..]
        .iter()
        .chain(&after[start..])
        .map(|s| new.transform.transform_point(s.position));
    let p = points.next()?;
    let mut area = Bounds { min: p, max: p };
    for p in points {
        area.min.x = area.min.x.min(p.x);
        area.min.y = area.min.y.min(p.y);
        area.max.x = area.max.x.max(p.x);
        area.max.y = area.max.y.max(p.y);
    }
    Some(expand_rect(area, width.max(1.) + 4.))
}

impl Stroke {
    pub(super) fn update(
        cache: &mut Option<Self>,
        ctx: &egui::Context,
        object: &SceneObject,
        source: &SourceFrame,
        document: Bounds,
        budget: &cookie_cutter_core::ImageMemoryBudget,
        live: bool,
    ) -> Result<bool> {
        let Some((samples, width, hardness, color)) = pen(object) else {
            return Ok(false);
        };
        if samples.len() < 3 {
            return Ok(false);
        }
        let Some(bounds) = annotation_bounds(object).intersection(document) else {
            return Ok(false);
        };
        let bounds = align(bounds, 1.);
        let area = (bounds.width() * bounds.height()) as u64;
        if !(256 * 256..=16 * 1024 * 1024).contains(&area) {
            return Ok(false);
        }
        if cache
            .as_ref()
            .is_some_and(|s| (live || s.raw.is_some()) && s.object == *object)
        {
            return Ok(true);
        }
        let compatible = |s: &&Self| {
            s.object.kind() == object.kind()
                && pen(&s.object).is_some_and(|(_, w, h, c)| (width, hardness, color) == (w, h, c))
        };
        let dirty = cache
            .as_ref()
            .filter(compatible)
            .filter(|_| live)
            .and_then(|s| tail_area(&s.object, object));
        let halo = mask_radius(width, hardness, 1.) as f64;
        if dirty.is_some_and(|area| !area.intersects(bounds))
            && let Some(stroke) = cache.as_mut().filter(|s| s.bounds == bounds)
        {
            stroke.object = object.clone();
            stroke.raw = None;
            return Ok(true);
        }
        let old = cache.as_ref().filter(compatible);
        let scratch = (SIDE as u64 + 2 * halo as u64).pow(2) * 16;
        let channels = if matches!(object.payload, SceneObjectPayload::Brush(_)) {
            1
        } else {
            4
        };
        let raw_bytes = if dirty.is_some() {
            0
        } else {
            (bounds.width() as u64 * channels).div_ceil(4) * 4 * bounds.height() as u64
        };
        let Ok(mut memory) = budget.try_reserve(raw_bytes + area * 8) else {
            return Ok(false);
        };
        let Ok(_scratch) = budget.try_reserve(scratch) else {
            return Ok(false);
        };
        let raw = if dirty.is_some() {
            None
        } else {
            Some(Coverage::draw(object, source, document, bounds)?)
        };
        let mut pages = BTreeMap::new();
        let mut retained = raw_bytes;
        for y in (0..source.height).step_by(SIDE) {
            for x in (0..source.width).step_by(SIDE) {
                let origin =
                    Point::new(document.min.x + f64::from(x), document.min.y + f64::from(y));
                let square = Rect {
                    min: origin,
                    max: Point::new(origin.x + SIDE as f64, origin.y + SIDE as f64),
                };
                let Some(page) = bounds.intersection(square) else {
                    continue;
                };
                // Preserve the original edge normalization at the stroke and monitor edges.
                let raster = expand_rect(page, halo).intersection(bounds).unwrap();
                let previous = old
                    .and_then(|s| s.pages.get(&(y, x)))
                    .filter(|p| p.bounds == page && p.raster == raster);
                // A page drawn during motion has its own coverage including
                // the blur halo. Compare it with the continuous path on release
                // so only pages with actual antialiasing differences get uploaded.
                let same = if let Some(dirty) = dirty {
                    !dirty.intersects(page)
                } else {
                    previous
                        .and_then(|p| {
                            p.preview
                                .as_ref()
                                .map(|mask| &mask.coverage)
                                .or_else(|| old?.raw.as_ref())
                        })
                        .zip(raw.as_ref())
                        .is_some_and(|(a, b)| a.rows(raster).eq(b.rows(raster)))
                };
                let (texture, preview) = if let Some(previous) = previous.filter(|_| same) {
                    (
                        previous.texture.clone(),
                        if live { previous.preview.clone() } else { None },
                    )
                } else {
                    let local = if raw.is_none() {
                        Some(Coverage::draw(object, source, document, raster)?)
                    } else {
                        None
                    };
                    let mask = raw.as_ref().or(local.as_ref()).unwrap();
                    let image = if mask.rows(raster).all(|row| row.iter().all(|b| *b == 0)) {
                        None
                    } else {
                        render(object, mask, page, raster)?
                    };
                    let texture = image.map(|image| {
                        ctx.load_texture("stroke-page", image, egui::TextureOptions::NEAREST)
                    });
                    let preview = if let Some(local) = local
                        && texture.is_some()
                    {
                        budget
                            .try_reserve(local.bytes.len() as u64)
                            .ok()
                            .map(|memory| {
                                Arc::new(PreviewMask {
                                    coverage: local,
                                    _memory: memory,
                                })
                            })
                    } else {
                        None
                    };
                    (texture, preview)
                };
                if texture.is_some() {
                    retained += (page.width() * page.height()) as u64 * 8;
                }
                pages.insert(
                    (y, x),
                    Page {
                        bounds: page,
                        raster,
                        texture,
                        preview,
                    },
                );
            }
        }
        memory.try_resize(retained)?;
        *cache = Some(Self {
            object: object.clone(),
            raw,
            bounds,
            pages,
            _memory: memory,
        });
        Ok(true)
    }

    pub(super) fn shapes(
        &self,
        document: Bounds,
        target: egui::Rect,
        clip: egui::Rect,
    ) -> impl Iterator<Item = egui::epaint::ClippedShape> + '_ {
        self.pages.values().filter_map(move |p| {
            let id = p.texture.as_ref()?.id();
            let rect = mapped_rect(p.bounds, document, target);
            Some(egui::epaint::ClippedShape {
                clip_rect: clip,
                shape: egui::Shape::image(id, rect, unit_uv(), Color32::WHITE),
            })
        })
    }
}

// Cairo antialiasing depends on the surface clip. Draw the path once at
// the original extent, then crop that exact coverage before feathering.
fn render(
    object: &SceneObject,
    raw: &Coverage,
    page: Bounds,
    raster: Bounds,
) -> Result<Option<egui::ColorImage>> {
    let w = raster.width() as i32;
    let h = raster.height() as i32;
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
    let stride = surface.stride() as usize;
    for (dst, src) in surface
        .data()?
        .chunks_exact_mut(stride)
        .zip(raw.rows(raster))
    {
        if raw.channels == 1 {
            for (pixel, &a) in dst.chunks_exact_mut(4).zip(src) {
                pixel.fill(a);
            }
        } else {
            dst[..src.len()].copy_from_slice(src);
        }
    }
    surface.mark_dirty();
    if let SceneObjectPayload::Brush(b) = &object.payload {
        let radius = mask_radius(b.size, b.hardness, 1.);
        if radius > 0 {
            let stride = surface.stride() as usize;
            blur_mask(&mut surface.data()?, stride, [w as u32, h as u32], radius);
            surface.mark_dirty();
        }
        let colored = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
        let ctx = cairo::Context::new(&colored)?;
        set_source(&ctx, b.color);
        ctx.mask_surface(&surface, 0., 0.)?;
        drop(ctx);
        surface = colored;
    }
    crop(surface, page, raster)
}
pub(super) fn crop(
    mut surface: cairo::ImageSurface,
    page: Bounds,
    raster: Bounds,
) -> Result<Option<egui::ColorImage>> {
    let stride = surface.stride() as usize;
    let bytes = surface.data()?;
    let offset =
        (page.min.y - raster.min.y) as usize * stride + (page.min.x - raster.min.x) as usize * 4;
    let size = [page.width() as usize, page.height() as usize];
    let mut pixels = Vec::with_capacity(size[0] * size[1]);
    for y in 0..size[1] {
        let start = offset + y * stride;
        pixels.extend(
            bytes[start..start + size[0] * 4]
                .chunks_exact(4)
                .map(cairo_color),
        );
    }
    Ok(pixels
        .iter()
        .any(|p| *p != Color32::TRANSPARENT)
        .then(|| egui::ColorImage::new(size, pixels)))
}
