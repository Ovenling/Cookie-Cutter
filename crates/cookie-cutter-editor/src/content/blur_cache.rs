//! Bounded, capture-local ordinary blur pixels. Cached crops still use the
//! original annotation textures, preserving preview/export texture sampling.
use super::{effect, is_spotlight};
use crate::SourceFrame;
use cookie_cutter_core::{
    CapturePixels, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation, IntRect, Rect,
    SceneObject, scene::SceneObjectPayload,
};
use egui::{Color32, ColorImage};
use std::os::fd::AsFd;

type Bounds = IntRect<CapturePixels>;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RADII: usize = 2;

#[derive(PartialEq)]
struct Key {
    source: (usize, u64, u64, u32, u32),
    document: Rect<GlobalLogical>,
    scale: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Filter {
    radius: u32,
    strong: bool,
}

struct Entry {
    filter: Filter,
    bounds: Bounds,
    image: ColorImage,
    memory: ImageMemoryReservation,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.image.pixels.fill(Color32::TRANSPARENT);
        std::hint::black_box(&mut self.image.pixels);
    }
}

#[derive(Default)]
pub(super) struct BlurCache {
    key: Option<Key>,
    entries: Vec<Entry>,
    enabled: bool,
}

impl BlurCache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns whether source geometry changed, invalidating old effect tiles.
    pub(super) fn begin(
        &mut self,
        objects: &[SceneObject],
        source: &SourceFrame,
        document: Rect<GlobalLogical>,
        scale: f64,
    ) -> bool {
        let Ok(stat) = rustix::fs::fstat(source.pixels.as_fd()) else {
            self.clear();
            self.enabled = false;
            return false;
        };
        let key = Key {
            source: (
                source.pixels.as_ref().as_ptr() as usize,
                stat.st_dev,
                stat.st_ino,
                source.width,
                source.height,
            ),
            document,
            scale,
        };
        let changed = self.key.as_ref() != Some(&key);
        if changed {
            self.clear();
            self.key = Some(key);
        }
        // On this grid, samples remain half a source pixel from a floor
        // boundary, independent of crop origin. Unusual imported geometries
        // retain the original path rather than changing its floating rounding.
        self.enabled = (0.25..=8.).contains(&scale)
            && document.width() * scale == f64::from(source.width)
            && document.height() * scale == f64::from(source.height)
            && [
                document.min.x,
                document.min.y,
                document.max.x,
                document.max.y,
            ]
            .into_iter()
            .all(|v| (v * scale).fract() == 0. && (v * scale).abs() < 1_048_576.)
            && !objects.iter().any(|o| o.visible && is_spotlight(o));
        self.entries.retain(|entry| {
            self.enabled
                && objects
                    .iter()
                    .any(|o| o.visible && filter(o, scale) == Some(entry.filter))
        });
        changed
    }

    pub(super) fn pixels(
        &mut self,
        object: &SceneObject,
        source: &SourceFrame,
        bounds: Rect<GlobalLogical>,
        size: [u32; 2],
        budget: &ImageMemoryBudget,
    ) -> Option<ColorImage> {
        if !self.enabled {
            return None;
        }
        let key = self.key.as_ref()?;
        let document = key.document;
        let scale = key.scale;
        let filter = filter(object, scale)?;
        let radius = filter.radius;
        let requested = grid(bounds, scale)?;
        if requested.width() != u64::from(size[0]) || requested.height() != u64::from(size[1]) {
            return None;
        }
        let index = self.entries.iter().position(|e| e.filter == filter);
        if let Some(index) = index
            && contains(self.entries[index].bounds, requested)
        {
            let entry = self.entries.remove(index);
            let pixels = crop(&entry.image, entry.bounds, requested);
            self.entries.insert(0, entry);
            return Some(pixels);
        }
        // Grow only into newly visited strips. Initial use filters exactly
        // the requested area, rather than paying for a full-screen blur.
        let expanded = index.map_or(requested, |i| union(self.entries[i].bounds, requested));
        let bytes = expanded
            .width()
            .checked_mul(expanded.height())?
            .checked_mul(4)?;
        if bytes > MAX_BYTES {
            return None;
        }
        let old_bytes = index.map_or(0, |i| self.entries[i].memory.bytes());
        while self.entries.len() - usize::from(index.is_some()) >= MAX_RADII
            || self.entries.iter().map(|e| e.memory.bytes()).sum::<u64>() - old_bytes + bytes
                > MAX_BYTES
        {
            // An existing matching entry is kept while growing. Other radii
            // are optional and may be evicted before reserving more pixels.
            let remove = self.entries.iter().rposition(|e| e.filter != filter)?;
            self.entries.remove(remove);
        }
        let index = self.entries.iter().position(|e| e.filter == filter);
        let missing = index.map_or_else(
            || vec![expanded],
            |i| difference(expanded, self.entries[i].bounds),
        );
        let scratch = missing
            .iter()
            .map(|r| {
                r.width()
                    .checked_add(u64::from(radius) * 2)?
                    .checked_mul(r.height().checked_add(u64::from(radius) * 2)?)?
                    .checked_mul(16)
            })
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .max()?;
        // Both old and new buffers remain charged during a growing copy;
        // optional allocation failure falls back to ordinary rasterization.
        let memory = budget.try_reserve(bytes).ok()?;
        let _scratch = budget.try_reserve(scratch).ok()?;
        let mut image = if let Some(index) = index {
            let mut image = ColorImage::filled(
                [expanded.width() as usize, expanded.height() as usize],
                Color32::TRANSPARENT,
            );
            blit(
                &mut image,
                expanded,
                &self.entries[index].image,
                self.entries[index].bounds,
            );
            image
        } else {
            effect(object, source, document, bounds, scale, size).ok()?
        };
        if index.is_some() {
            for area in missing {
                let rect = Rect::from_xywh(
                    area.min_x as f64 / scale,
                    area.min_y as f64 / scale,
                    area.width() as f64 / scale,
                    area.height() as f64 / scale,
                )
                .ok()?;
                let strip = effect(
                    object,
                    source,
                    document,
                    rect,
                    scale,
                    [area.width() as u32, area.height() as u32],
                )
                .ok()?;
                blit(&mut image, expanded, &strip, area);
            }
        }
        if let Some(index) = index {
            self.entries.remove(index);
        }
        let pixels = crop(&image, expanded, requested);
        self.entries.insert(
            0,
            Entry {
                filter,
                bounds: expanded,
                image,
                memory,
            },
        );
        Some(pixels)
    }
}

fn filter(object: &SceneObject, scale: f64) -> Option<Filter> {
    let amount = match object.payload {
        SceneObjectPayload::Blur { radius } => radius.min(96.),
        SceneObjectPayload::StrongBlur { radius, .. } => (radius * 2.5).clamp(24., 96.),
        _ => return None,
    };
    if !amount.is_finite() || amount <= 0. {
        return None;
    }
    Some(Filter {
        radius: (amount * scale).ceil().clamp(1., 512.) as u32,
        strong: matches!(object.payload, SceneObjectPayload::StrongBlur { .. }),
    })
}

fn grid(bounds: Rect<GlobalLogical>, scale: f64) -> Option<Bounds> {
    let [x0, y0, x1, y1] =
        [bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y].map(|v| v * scale);
    if [x0, y0, x1, y1]
        .into_iter()
        .any(|v| !v.is_finite() || (v - v.round()).abs() > 0.000_001)
    {
        return None;
    }
    Bounds::new(
        x0.round() as i64,
        y0.round() as i64,
        x1.round() as i64,
        y1.round() as i64,
    )
    .ok()
}

fn contains(a: Bounds, b: Bounds) -> bool {
    a.min_x <= b.min_x && a.min_y <= b.min_y && a.max_x >= b.max_x && a.max_y >= b.max_y
}

fn union(a: Bounds, b: Bounds) -> Bounds {
    Bounds::new(
        a.min_x.min(b.min_x),
        a.min_y.min(b.min_y),
        a.max_x.max(b.max_x),
        a.max_y.max(b.max_y),
    )
    .unwrap()
}

fn difference(outer: Bounds, inner: Bounds) -> Vec<Bounds> {
    [
        (outer.min_x, outer.min_y, outer.max_x, inner.min_y),
        (outer.min_x, inner.max_y, outer.max_x, outer.max_y),
        (outer.min_x, inner.min_y, inner.min_x, inner.max_y),
        (inner.max_x, inner.min_y, outer.max_x, inner.max_y),
    ]
    .into_iter()
    .filter(|&(x0, y0, x1, y1)| x1 > x0 && y1 > y0)
    .map(|(x0, y0, x1, y1)| Bounds::new(x0, y0, x1, y1).unwrap())
    .collect()
}

fn blit(target: &mut ColorImage, target_bounds: Bounds, source: &ColorImage, area: Bounds) {
    let width = area.width() as usize;
    let x = (area.min_x - target_bounds.min_x) as usize;
    let y = (area.min_y - target_bounds.min_y) as usize;
    for (row, input) in source.pixels.chunks_exact(width).enumerate() {
        let start = (row + y) * target.size[0] + x;
        target.pixels[start..start + width].copy_from_slice(input);
    }
}

fn crop(source: &ColorImage, cached: Bounds, requested: Bounds) -> ColorImage {
    let width = requested.width() as usize;
    let height = requested.height() as usize;
    let x = (requested.min_x - cached.min_x) as usize;
    let y = (requested.min_y - cached.min_y) as usize;
    let mut pixels = Vec::with_capacity(width * height);
    for row in y..y + height {
        let start = row * source.size[0] + x;
        pixels.extend_from_slice(&source.pixels[start..start + width]);
    }
    ColorImage::new([width, height], pixels)
}
