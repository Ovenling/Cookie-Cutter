//! Reuse EGL's back buffers on software rasterizers. Keep geometry, never a pixel copy.
use egui::{
    ClippedPrimitive, Rect, TexturesDelta,
    epaint::{Mesh, Primitive},
};

pub enum FrameDamage {
    Full,
    Unchanged,
    Partial(Vec<[i32; 4]>),
}

pub fn outside(rect: Rect, hole: Rect) -> impl Iterator<Item = Rect> {
    let (top, rest) = rect.split_top_bottom_at_y(hole.top());
    let (middle, bottom) = rest.split_top_bottom_at_y(hole.bottom());
    let (left, rest) = middle.split_left_right_at_x(hole.left());
    let (_, right) = rest.split_left_right_at_x(hole.right());
    [top, bottom, left, right]
        .into_iter()
        .filter(Rect::is_positive)
}

// A fixed grid bounds memory independently of output resolution.
#[derive(Clone, Copy)]
struct Damage([u128; 128]);

impl Default for Damage {
    fn default() -> Self {
        Self([0; 128])
    }
}

impl Damage {
    fn add(&mut self, rect: Rect, cell: egui::Vec2) {
        if !rect.is_positive() {
            return;
        }
        let min = rect.min.to_vec2() / cell;
        let max = rect.max.to_vec2() / cell;
        let mask = |x: f32| u128::MAX.checked_shl((x as u32).min(128)).unwrap_or(0);
        let bits = mask(min.x) ^ mask(max.x.ceil());
        for row in &mut self.0[(min.y as usize).min(128)..(max.y.ceil() as usize).min(128)] {
            *row |= bits;
        }
    }

    fn mesh(&mut self, mesh: &Mesh, clip: Rect, cell: egui::Vec2) {
        for tri in mesh.indices.chunks_exact(3) {
            let mut bounds = Rect::NOTHING;
            for &i in tri {
                bounds.extend_with(mesh.vertices[i as usize].pos);
            }
            self.add(bounds.expand(2.).intersect(clip), cell);
        }
    }

    fn between(old: &[ClippedPrimitive], new: &[ClippedPrimitive], cell: egui::Vec2) -> Self {
        let mut damage = Self::default();
        for i in 0..old.len().max(new.len()) {
            let pair = [old.get(i), new.get(i)];
            if let [Some(a), Some(b)] = pair
                && let (Primitive::Mesh(x), Primitive::Mesh(y)) = (&a.primitive, &b.primitive)
                && x == y
            {
                if a.clip_rect != b.clip_rect {
                    let common = a.clip_rect.intersect(b.clip_rect);
                    for rect in [a.clip_rect, b.clip_rect] {
                        if common.is_positive() {
                            for band in outside(rect, common) {
                                damage.add(band, cell);
                            }
                        } else {
                            damage.add(rect, cell);
                        }
                    }
                }
                continue;
            }
            for p in pair.into_iter().flatten() {
                if let Primitive::Mesh(mesh) = &p.primitive {
                    damage.mesh(mesh, p.clip_rect, cell);
                }
            }
        }
        damage
    }

    // Merge equal runs vertically. Disjoint scissors avoid double blending.
    fn rects(mut self, cell: egui::Vec2) -> Vec<Rect> {
        let original = self;
        let mut rects = Vec::new();
        for y in 0..128 {
            while self.0[y] != 0 {
                if rects.len() >= 24 {
                    // A diagonal stroke can cross many cells. Bound the draw
                    // calls with disjoint horizontal bands, preserving gaps
                    // between distant rows instead of repainting the screen.
                    rects.clear();
                    for (i, rows) in original.0.chunks_exact(8).enumerate() {
                        let mask = rows.iter().fold(0, |bits, row| bits | row);
                        if mask != 0 {
                            rects.push(Rect::from_min_max(
                                egui::pos2(
                                    mask.trailing_zeros() as f32 * cell.x,
                                    (i * 8) as f32 * cell.y,
                                ),
                                egui::pos2(
                                    (128 - mask.leading_zeros()) as f32 * cell.x,
                                    ((i + 1) * 8) as f32 * cell.y,
                                ),
                            ));
                        }
                    }
                    return rects;
                }
                let x = self.0[y].trailing_zeros();
                let width = (self.0[y] >> x).trailing_ones();
                let mask = (u128::MAX >> (128 - width)) << x;
                let mut end = y;
                while end < 128 && self.0[end] & mask == mask {
                    self.0[end] &= !mask;
                    end += 1;
                }
                rects.push(Rect::from_min_max(
                    egui::pos2(x as f32 * cell.x, y as f32 * cell.y),
                    egui::pos2((x + width) as f32 * cell.x, end as f32 * cell.y),
                ));
            }
        }
        rects
    }
}

#[derive(Default)]
pub struct History {
    size: [u32; 2],
    scale: f32,
    last: Vec<ClippedPrimitive>,
    recent: std::collections::VecDeque<Damage>,
}

impl History {
    // Age N means the selected buffer is missing N-1 previous swaps plus
    // this frame. Store each swap's own changes, never its accumulated repairs.
    fn repair(&self, mut damage: Damage, age: usize) -> Option<Damage> {
        if age == 0 || age > self.recent.len() + 1 || self.last.is_empty() {
            return None;
        }
        for previous in self.recent.iter().take(age - 1) {
            for (row, bits) in damage.0.iter_mut().zip(previous.0) {
                *row |= bits;
            }
        }
        Some(damage)
    }

    pub fn paint(
        &mut self,
        painter: &mut egui_glow::Painter,
        size: [u32; 2],
        scale: f32,
        mut frame: Vec<ClippedPrimitive>,
        delta: &TexturesDelta,
        age: usize,
    ) -> FrameDamage {
        let cacheable = frame
            .iter()
            .try_fold(0usize, |bytes, p| match &p.primitive {
                Primitive::Mesh(m) => Some(bytes + m.bytes_used()),
                Primitive::Callback(_) => None,
            })
            .is_some_and(|bytes| bytes <= 2 * 1024 * 1024);
        // Replacing an annotation normally allocates a fresh texture ID.
        // Mesh comparison covers that change. An in-place upload (e.g. the
        // font atlas) can change an otherwise identical mesh and needs repair.
        let overwrites = delta.set.iter().any(|(id, _)| {
            self.last
                .iter()
                .any(|p| matches!(&p.primitive,Primitive::Mesh(m) if m.texture_id==*id))
        });
        if !cacheable || self.size != size || self.scale != scale || overwrites {
            *self = Self::default();
        }
        let cell = egui::vec2(size[0] as f32, size[1] as f32) / (scale * 128.);
        let damage = if self.last.is_empty() {
            Damage([u128::MAX; 128])
        } else {
            Damage::between(&self.last, &frame, cell)
        };
        for (id, image) in &delta.set {
            painter.set_texture(*id, image);
        }
        // The front buffer already matches. Do not rotate the history or
        // submit a frame for an unaffected monitor.
        if delta.is_empty() && damage.0.iter().all(|row| *row == 0) && age > 0 {
            return FrameDamage::Unchanged;
        }
        let regions = self.repair(damage, age).map(|d| d.rects(cell));
        if let Some(rects) = &regions {
            // Changed meshes contributed every triangle to damage. Draw them
            // once (especially long dashed outlines), in original paint order.
            // Unchanged meshes only need replay within the repair scissors.
            for (index, p) in frame.iter_mut().enumerate() {
                let Primitive::Mesh(mesh) = &p.primitive else {
                    unreachable!("callbacks invalidate frame history")
                };
                let unchanged = self
                    .last
                    .get(index)
                    .is_some_and(|old| matches!(&old.primitive, Primitive::Mesh(m) if m == mesh));
                if !unchanged {
                    painter.paint_primitives(size, scale, std::slice::from_ref(p));
                    continue;
                }
                let bounds = mesh.calc_bounds().expand(2.);
                let original = p.clip_rect;
                for rect in rects {
                    p.clip_rect = original.intersect(*rect);
                    if p.clip_rect.is_positive() && bounds.intersects(p.clip_rect) {
                        painter.paint_primitives(size, scale, std::slice::from_ref(p));
                    }
                }
                p.clip_rect = original;
            }
        } else {
            painter.paint_primitives(size, scale, &frame);
        }
        for &id in &delta.free {
            painter.free_texture(id);
        }
        if cacheable {
            self.last = frame;
            self.size = size;
            self.scale = scale;
            self.recent.push_front(damage);
            self.recent.truncate(3);
        }
        let Some(rects) = regions else {
            return FrameDamage::Full;
        };
        FrameDamage::Partial(egl_rects(&rects, size, scale))
    }
}

// Match egui_glow's scissor rounding, then convert to EGL's bottom-left origin.
fn egl_rects(rects: &[Rect], size: [u32; 2], scale: f32) -> Vec<[i32; 4]> {
    let pixel = |v: f32| (v * scale).round() as i32;
    rects
        .iter()
        .map(|r| {
            [
                pixel(r.left()),
                size[1] as i32 - pixel(r.bottom()),
                pixel(r.right()) - pixel(r.left()),
                pixel(r.bottom()) - pixel(r.top()),
            ]
        })
        .filter(|r| r[2] > 0 && r[3] > 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn fractional_scissors_share_an_edge_and_flip_y() {
        let left = Rect::from_min_max(pos2(0., 1.), pos2(5., 9.));
        let right = Rect::from_min_max(pos2(5., 1.), pos2(8., 9.));
        assert_eq!(
            egl_rects(&[left, right], [10, 20], 1.25),
            [[0, 9, 6, 10], [6, 9, 4, 10]]
        );
    }

    #[test]
    fn scissor_bands_cover_only_the_dimmed_area() {
        let screen = Rect::from_min_max(pos2(0., 0.), pos2(100., 100.));
        for hole in [
            screen,
            Rect::from_min_max(pos2(13.5, 4.), pos2(100., 74.)),
            Rect::from_min_max(pos2(10., 10.), pos2(90., 90.)),
        ] {
            let bands: Vec<_> = outside(screen, hole).collect();
            assert_eq!(
                bands.iter().map(Rect::area).sum::<f32>() + hole.area(),
                screen.area()
            );
            for (i, band) in bands.iter().enumerate() {
                assert!(!band.intersect(hole).is_positive());
                assert!(bands[..i].iter().all(|b| !b.intersect(*band).is_positive()));
            }
        }
    }

    #[test]
    fn clip_changes_repair_both_edges_without_repainting_the_middle() {
        let cell = vec2(10., 10.);
        let make = |x| ClippedPrimitive {
            clip_rect: Rect::from_min_size(pos2(x, 0.), vec2(1260., 1280.)),
            primitive: Primitive::Mesh(Mesh::default()),
        };
        let damage = Damage::between(&[make(0.)], &[make(20.)], cell);
        assert_eq!(damage.0, [(3u128 << 126) | 3; 128]);
        assert_eq!(damage.rects(cell).len(), 2);
    }

    #[test]
    fn buffer_age_uses_only_missing_swaps_and_rejects_unknown_contents() {
        let frame = ClippedPrimitive {
            clip_rect: Rect::EVERYTHING,
            primitive: Primitive::Mesh(Mesh::default()),
        };
        let history = History {
            last: vec![frame],
            recent: [Damage([2; 128]), Damage([4; 128])].into(),
            ..Default::default()
        };
        let damage = Damage([1; 128]);
        assert!(history.repair(damage, 0).is_none());
        assert_eq!(history.repair(damage, 1).unwrap().0, [1; 128]);
        assert_eq!(history.repair(damage, 2).unwrap().0, [3; 128]);
        assert_eq!(history.repair(damage, 3).unwrap().0, [7; 128]);
        assert!(history.repair(damage, 4).is_none());
        assert!(History::default().repair(damage, 1).is_none());
    }

    #[test]
    fn moving_geometry_clears_the_old_position_and_draws_the_new_one() {
        let make = |x| {
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(
                Rect::from_min_size(pos2(x, 13.), vec2(4., 4.)),
                egui::Color32::WHITE,
            );
            ClippedPrimitive {
                clip_rect: Rect::EVERYTHING,
                primitive: Primitive::Mesh(mesh),
            }
        };
        let damage = Damage::between(&[make(3.)], &[make(1273.)], vec2(10., 10.));
        assert_eq!(damage.0[1], (1u128 << 127) | 1);
        assert_eq!(damage.rects(vec2(10., 10.)).len(), 2);
    }

    #[test]
    fn diagonal_strokes_keep_bounded_disjoint_repair_bands() {
        let mut damage = Damage::default();
        for (i, row) in damage.0.iter_mut().enumerate() {
            *row = 1u128 << i;
        }
        let bands = damage.rects(vec2(1., 1.));
        assert_eq!(bands.len(), 16);
        for i in 0..128 {
            let p = pos2(i as f32 + 0.5, i as f32 + 0.5);
            assert_eq!(bands.iter().filter(|r| r.contains(p)).count(), 1);
        }
    }

    #[test]
    fn merged_scissors_cover_each_changed_cell_once() {
        let cell = vec2(1., 1.);
        let mut damage = Damage::default();
        damage.add(Rect::from_min_max(pos2(-1., -1.), pos2(129., 1.5)), cell);
        damage.add(Rect::from_min_max(pos2(26.3, 1.2), pos2(128., 127.9)), cell);
        damage.add(Rect::from_min_max(pos2(3., 5.), pos2(30., 9.)), cell);
        let rects = damage.rects(cell);
        for y in 0..128 {
            for x in 0..128 {
                let point = pos2(x as f32 + 0.5, y as f32 + 0.5);
                assert_eq!(
                    rects.iter().filter(|r| r.contains(point)).count(),
                    usize::from(y < 2 || x >= 26 || (x >= 3 && (5..9).contains(&y)))
                );
            }
        }
    }
}
