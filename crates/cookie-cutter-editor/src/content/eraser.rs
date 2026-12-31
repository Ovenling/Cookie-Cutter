//! Native preview for an eraser drag. A page is always drawn from the
//! original annotation and its ordered masks, never from already erased pixels.
use super::*;

const SIDE: usize = 128;
type Bounds = Rect<GlobalLogical>;

struct Page {
    bounds: Bounds,
    texture: Option<egui::TextureHandle>,
}

pub(super) struct Preview {
    object: SceneObject,
    masks: Vec<SceneObject>,
    bounds: Bounds,
    pages: Vec<Page>,
    _memory: cookie_cutter_core::ImageMemoryReservation,
}

fn mask(object: &SceneObject) -> Option<(f64, f64)> {
    match object.payload {
        SceneObjectPayload::Eraser {
            width, hardness, ..
        } => Some((width, hardness)),
        _ => None,
    }
}

impl Preview {
    fn damage(
        &self,
        object: &SceneObject,
        masks: &[SceneObject],
        bounds: Bounds,
    ) -> Option<Bounds> {
        let (old, earlier) = self.masks.split_last()?;
        let (next, prior) = masks.split_last()?;
        if self.object != *object
            || self.bounds != bounds
            || earlier != prior
            || mask(old) != mask(next)
        {
            return None;
        }
        stroke::tail_area(old, next)
    }

    pub(super) fn shapes(
        &self,
        document: Bounds,
        target: egui::Rect,
        clip: egui::Rect,
    ) -> impl Iterator<Item = egui::epaint::ClippedShape> + '_ {
        self.pages.iter().filter_map(move |page| {
            let id = page.texture.as_ref()?.id();
            Some(egui::epaint::ClippedShape {
                clip_rect: clip,
                shape: egui::Shape::image(
                    id,
                    mapped_rect(page.bounds, document, target),
                    unit_uv(),
                    Color32::WHITE,
                ),
            })
        })
    }
}

impl Content {
    pub(super) fn erase_preview(
        &mut self,
        ctx: &egui::Context,
        object: &SceneObject,
        masks: &[SceneObject],
        source: &SourceFrame,
        document: Bounds,
        bounds: Bounds,
    ) -> Result<bool> {
        let old = self.erasing.get(&object.id);
        let dirty = old.and_then(|previous| previous.damage(object, masks, bounds));
        if dirty.is_some_and(|area| !area.intersects(bounds)) {
            return Ok(true);
        }
        let brush = match &object.payload {
            SceneObjectPayload::Brush(b) => mask_radius(b.size, b.hardness, 1.),
            _ => 0,
        };
        let halo = masks
            .iter()
            .filter_map(mask)
            .map(|(w, h)| mask_radius(w, h, 1.))
            .max()
            .unwrap_or(0)
            .max(brush);
        let size = [bounds.width() as u32, bounds.height() as u32];
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 8;
        let Ok(mut memory) = self.budget.try_reserve(bytes) else {
            return Ok(false);
        };
        let Ok(_scratch) = self
            .budget
            .try_reserve((SIDE + 2 * halo).pow(2) as u64 * 16)
        else {
            return Ok(false);
        };
        let mut pages = Vec::new();
        let mut retained = 0;
        for y in (0..size[1]).step_by(SIDE) {
            for x in (0..size[0]).step_by(SIDE) {
                let min = Point::new(bounds.min.x + f64::from(x), bounds.min.y + f64::from(y));
                let page = Rect {
                    min,
                    max: Point::new(
                        (min.x + SIDE as f64).min(bounds.max.x),
                        (min.y + SIDE as f64).min(bounds.max.y),
                    ),
                };
                let texture = if dirty.is_some_and(|area| !area.intersects(page))
                    && let Some(previous) = old.and_then(|preview| preview.pages.get(pages.len()))
                {
                    previous.texture.clone()
                } else {
                    let raster = expand_rect(page, halo as f64).intersection(bounds).unwrap();
                    let surface = draw_surface(
                        object,
                        masks,
                        source,
                        document,
                        raster,
                        1.,
                        [raster.width() as u32, raster.height() as u32],
                    )?;
                    stroke::crop(surface, page, raster)?.map(|image| {
                        ctx.load_texture("eraser-page", image, egui::TextureOptions::NEAREST)
                    })
                };
                if texture.is_some() {
                    retained += (page.width() * page.height()) as u64 * 8;
                }
                pages.push(Page {
                    bounds: page,
                    texture,
                });
            }
        }
        memory.try_resize(retained)?;
        self.erasing.insert(
            object.id,
            Preview {
                object: object.clone(),
                bounds,
                masks: masks.to_vec(),
                pages,
                _memory: memory,
            },
        );
        Ok(true)
    }
}
