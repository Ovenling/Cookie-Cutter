//! Coarse-to-fine layout proposals from whitespace, independent of app or site.
use super::{BoxPixels, Grid};
use cookie_cutter_core::{
    ImageMemoryBudget, ImageMemoryReservation, protected_mapping_allocation_bytes,
};
use cookie_cutter_render::Image;
use std::{collections::VecDeque, time::Instant};

const MAX_AREAS: usize = 80;
const MAX_DEPTH: usize = 5;
const MAX_LAYOUTS: usize = 192;

struct Occupancy {
    sums: Image,
    _memory: ImageMemoryReservation,
}

impl Occupancy {
    fn new(grid: &Grid, memory: &ImageMemoryBudget, deadline: Instant) -> Option<Self> {
        let (w, h) = (grid.image.width(), grid.image.height());
        let bytes = protected_mapping_allocation_bytes(u64::from(w + 1) * u64::from(h + 1) * 4)?;
        let reservation = memory.try_reserve(bytes + 32768 * 4).ok()?;
        let bg = grid.background(BoxPixels { x: 0, y: 0, w, h }, deadline)?;
        let mut sums = Image::transparent(w + 1, h + 1).ok()?;
        let bytes = sums.as_rgba_mut();
        let stride = (w + 1) as usize;
        for y in 0..h {
            if Instant::now() >= deadline {
                return None;
            }
            let mut row = 0_u32;
            for x in 0..w {
                let pixel = grid.image.pixel(x, y)?;
                row += u32::from(pixel[3] >= 250 && super::color_distance(pixel, bg) >= 10);
                let above = (y as usize * stride + x as usize + 1) * 4;
                let at = above + stride * 4;
                let value = row + u32::from_ne_bytes(bytes[above..above + 4].try_into().ok()?);
                bytes[at..at + 4].copy_from_slice(&value.to_ne_bytes());
            }
        }
        Some(Self {
            sums,
            _memory: reservation,
        })
    }

    fn tight_bounds(&self, area: BoxPixels) -> Option<BoxPixels> {
        let xs: Vec<_> = (area.x..area.x + area.w)
            .filter(|x| {
                self.count(BoxPixels {
                    x: *x,
                    w: 1,
                    ..area
                }) > 0
            })
            .collect();
        let ys: Vec<_> = (area.y..area.y + area.h)
            .filter(|y| {
                self.count(BoxPixels {
                    y: *y,
                    h: 1,
                    ..area
                }) > 0
            })
            .collect();
        let x = xs.first()?.saturating_sub(1).max(area.x);
        let y = ys.first()?.saturating_sub(1).max(area.y);
        let right = (xs.last()? + 2).min(area.x + area.w);
        let bottom = (ys.last()? + 2).min(area.y + area.h);
        Some(BoxPixels {
            x,
            y,
            w: right - x,
            h: bottom - y,
        })
    }

    fn count(&self, b: BoxPixels) -> u32 {
        let at = |x, y| u32::from_ne_bytes(self.sums.pixel(x, y).unwrap_or([0; 4]));
        at(b.x + b.w, b.y + b.h) + at(b.x, b.y) - at(b.x + b.w, b.y) - at(b.x, b.y + b.h)
    }
}

impl Grid {
    pub(super) fn layouts(
        &self,
        atoms: &[BoxPixels],
        memory: &ImageMemoryBudget,
        deadline: Instant,
    ) -> Vec<BoxPixels> {
        let Some(occupancy) = Occupancy::new(self, memory, deadline) else {
            return Vec::new();
        };
        let root = BoxPixels {
            x: 0,
            y: 0,
            w: self.image.width(),
            h: self.image.height(),
        };
        let mut pending = VecDeque::from([(root, 0)]);
        let mut seen = vec![root];
        let mut results = Vec::new();
        while let Some((area, depth)) = pending.pop_front() {
            if Instant::now() >= deadline || results.len() >= MAX_LAYOUTS {
                break;
            }
            if depth >= MAX_DEPTH {
                continue;
            }
            let vertical = self.layout_gaps(&occupancy, area, true, atoms, deadline);
            let horizontal = self.layout_gaps(&occupancy, area, false, atoms, deadline);
            let score = |gaps: &[(u32, u32)], vertical| {
                let scale = if vertical {
                    self.bounds.width() / f64::from(root.w)
                } else {
                    self.bounds.height() / f64::from(root.h)
                };
                gaps.iter()
                    .map(|(a, b)| f64::from(b - a) * scale)
                    .fold(0., f64::max)
            };
            let chosen_vertical = score(&vertical, true) > score(&horizontal, false);
            for (vertical, gaps) in [(true, vertical), (false, horizontal)] {
                if gaps.is_empty() || (depth > 0 && vertical != chosen_vertical) {
                    continue;
                }
                let origin = if vertical { area.x } else { area.y };
                let length = if vertical { area.w } else { area.h };
                let widest = gaps.iter().map(|(a, b)| b - a).max().unwrap();
                let mut children = Vec::new();
                let child = |from, to| {
                    if vertical {
                        BoxPixels {
                            x: from,
                            w: to - from,
                            ..area
                        }
                    } else {
                        BoxPixels {
                            y: from,
                            h: to - from,
                            ..area
                        }
                    }
                };
                if depth == 0 {
                    // Preserve two useful top-level views: sidebar/content and
                    // header/body. Deeper levels use coherent disjoint groups.
                    let &(start, end) = if vertical {
                        gaps.iter().max_by_key(|(a, b)| b - a).unwrap()
                    } else {
                        &gaps[0]
                    };
                    children.extend([child(origin, start), child(end, origin + length)]);
                } else {
                    // Wider gutters separate sections; smaller gaps remain inside
                    // the parent group rather than generating every possible range.
                    let mut from = origin;
                    for (start, end) in gaps.iter().filter(|(a, b)| (b - a) * 3 >= widest * 2) {
                        children.push(child(from, *start));
                        from = *end;
                    }
                    children.push(child(from, origin + length));
                    // Also retain the body beneath a short toolbar/header.
                    let (start, end) = gaps[0];
                    if !vertical && area.w > root.w / 2 && depth == 1 && start - origin < length / 5
                    {
                        children.push(child(end, origin + length));
                    }
                }
                for mut child in children {
                    if Instant::now() >= deadline || results.len() >= MAX_LAYOUTS {
                        break;
                    }
                    let subdivision = child;
                    if !vertical && (depth > 0 || child.h < root.h / 2) {
                        // Row groups describe their content, not the full pane's
                        // width or the empty space beneath its last message.
                        let tight = occupancy.tight_bounds(child).unwrap_or(child);
                        // A full-width top toolbar keeps its edge-to-edge target.
                        if depth > 0 || tight.w * 3 < root.w * 2 {
                            child = tight;
                        }
                    }
                    // Whitespace subdivision can end inside the small safety
                    // margin of a text/card target. Keep that target's complete
                    // bounds, or the smaller layout suggestion wins hover and
                    // clips the very descenders the text pass recovered.
                    let edge = child;
                    for atom in atoms {
                        if edge.overlap_fraction(*atom) > 0.
                            && atom.x >= edge.x.saturating_sub(2)
                            && atom.y >= edge.y.saturating_sub(2)
                            && atom.right() <= edge.right() + 2
                            && atom.bottom() <= edge.bottom() + 2
                        {
                            child = child.union(*atom);
                        }
                    }
                    if f64::from(child.w) * self.bounds.width() / f64::from(root.w) < 64.
                        || f64::from(child.h) * self.bounds.height() / f64::from(root.h) < 24.
                        || occupancy.count(child) < 20
                    {
                        continue;
                    }
                    if !results.contains(&child) {
                        results.push(child);
                    }
                    if seen.len() < MAX_AREAS && !seen.contains(&subdivision) {
                        seen.push(subdivision);
                        pending.push_back((subdivision, depth + 1));
                    }
                }
            }
        }
        results
    }

    fn layout_gaps(
        &self,
        occupancy: &Occupancy,
        area: BoxPixels,
        vertical: bool,
        atoms: &[BoxPixels],
        deadline: Instant,
    ) -> Vec<(u32, u32)> {
        let (origin, length, span, scale, minimum_child, minimum_gap) = if vertical {
            (
                area.x,
                area.w,
                area.h,
                self.bounds.width() / f64::from(self.image.width()),
                64.,
                10.,
            )
        } else {
            (
                area.y,
                area.h,
                area.w,
                self.bounds.height() / f64::from(self.image.height()),
                24.,
                6.,
            )
        };
        let minimum_child = (minimum_child / scale).ceil() as u32;
        let minimum_gap = (minimum_gap / scale).ceil().max(2.) as u32;
        let mut gaps = Vec::new();
        let mut start = None;
        // Permit isolated rules/border pixels, but not a band of actual content.
        let noise = (span / 180).max(1);
        for offset in 0..=length {
            if Instant::now() >= deadline {
                break;
            }
            let empty = offset < length
                && occupancy.count(if vertical {
                    BoxPixels {
                        x: origin + offset,
                        w: 1,
                        ..area
                    }
                } else {
                    BoxPixels {
                        y: origin + offset,
                        h: 1,
                        ..area
                    }
                }) <= noise;
            if empty {
                start.get_or_insert(offset);
                continue;
            }
            let Some(from) = start.take() else { continue };
            if offset - from < minimum_gap
                || from < minimum_child
                || length - offset < minimum_child
            {
                continue;
            }
            let gap = if vertical {
                BoxPixels {
                    x: origin + from,
                    w: offset - from,
                    ..area
                }
            } else {
                BoxPixels {
                    y: origin + from,
                    h: offset - from,
                    ..area
                }
            };
            // A quiet stripe within a picture, paragraph or thumbnail caption
            // is not a layout gutter. Preserve the existing smaller targets.
            let gap_core = if vertical && gap.w > 2 {
                BoxPixels {
                    x: gap.x + 1,
                    w: gap.w - 2,
                    ..gap
                }
            } else if !vertical && gap.h > 2 {
                BoxPixels {
                    y: gap.y + 1,
                    h: gap.h - 2,
                    ..gap
                }
            } else {
                gap
            };
            if atoms.iter().any(|a| {
                let crosses = if vertical {
                    a.x < gap.x + gap.w && a.x + a.w > gap.x
                } else {
                    a.y < gap.y + gap.h && a.y + a.h > gap.y
                };
                crosses && gap_core.overlap_fraction(*a) > 0.
            }) {
                continue;
            }
            let (before, after) = if vertical {
                (
                    BoxPixels { w: from, ..area },
                    BoxPixels {
                        x: origin + offset,
                        w: length - offset,
                        ..area
                    },
                )
            } else {
                (
                    BoxPixels { h: from, ..area },
                    BoxPixels {
                        y: origin + offset,
                        h: length - offset,
                        ..area
                    },
                )
            };
            if occupancy.count(before) >= 20 && occupancy.count(after) >= 20 {
                gaps.push((origin + from, origin + offset));
            }
        }
        gaps
    }
}
