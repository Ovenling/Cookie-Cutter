//! Local panel proposals from captured pixels, without OCR or accessibility queries.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

mod content;
mod layout;
mod rows;

use cookie_cutter_core::{
    GlobalLogical, ImageMemoryBudget, ImageMemoryReservation, Point, Rect, config::LimitsConfig,
    protected_mapping_allocation_bytes,
};
use cookie_cutter_editor_protocol::RegionTarget;
use cookie_cutter_render::{CapturedOutput, Image};
use std::time::Instant;

const MAX_GRID_SIDE: u32 = 960;
const MAX_DEPTH: usize = 6;
const MIN_WIDTH: f64 = 80.;
const MIN_HEIGHT: f64 = 24.;

type Bounds = Rect<GlobalLogical>;

#[derive(Debug, Default)]
pub(super) struct Sections {
    pub(super) bounds: Vec<Bounds>,
    pub(super) sibling_groups: Vec<Vec<Bounds>>,
}

/// Preserve front-to-back ordering. A section may only be hit on a visible
/// monitor, and always precedes its parent window in the hit list.
pub(super) fn append_targets(
    targets: &mut Vec<RegionTarget>,
    bounds: Bounds,
    hits: &[Bounds],
    sections: Option<&Sections>,
    include_window: bool,
) {
    for &hit in hits {
        if let Some(sections) = sections {
            targets.extend(sections.bounds.iter().filter_map(|section| {
                Some(RegionTarget {
                    bounds: section.intersection(bounds)?,
                    hit_bounds: section.intersection(hit)?,
                    section: true,
                    sibling_group: sections
                        .sibling_groups
                        .iter()
                        .find(|group| group.contains(section))
                        .and_then(|group| group.iter().copied().reduce(Rect::union_bounds)),
                })
            }));
        }
        if include_window {
            targets.push(RegionTarget {
                bounds,
                hit_bounds: hit,
                section: false,
                sibling_group: None,
            });
        }
    }
}

/// Analyze one frozen desktop. A display may be an individual output image
/// or a monitor-sized part of a shared virtual-screen image. Report results
/// incrementally, with one deadline and proposal limit across all displays.
pub(super) fn analyze(
    windows: impl IntoIterator<Item = (usize, Bounds)>,
    displays: &[(&CapturedOutput, Bounds)],
    memory: &ImageMemoryBudget,
    deadline: Instant,
    limits: &LimitsConfig,
    mut publish: impl FnMut(usize, Sections) -> bool,
) {
    let mut remaining = limits.maximum_easy_section_selection_sections;
    let mut covered = Vec::new();
    for (index, window) in windows
        .into_iter()
        .take(limits.maximum_easy_section_selection_windows)
    {
        for &(output, display) in displays {
            if remaining == 0 || Instant::now() >= deadline {
                return;
            }
            let Some(crop) = window.intersection(display) else {
                continue;
            };
            // Never attribute pixels from a foreground window to a covered one.
            if covered.iter().any(|front| crop.intersects(*front)) {
                continue;
            }
            let Some(grid) = Grid::sample(output, crop, memory, deadline) else {
                continue;
            };
            let (mut bounds, sibling_groups) = grid.detect(memory, deadline);
            if Instant::now() >= deadline {
                return;
            }
            bounds.truncate(remaining);
            remaining -= bounds.len();
            if !bounds.is_empty()
                && !publish(
                    index,
                    Sections {
                        bounds,
                        sibling_groups,
                    },
                )
            {
                return;
            }
        }
        covered.push(window);
    }
}

struct Grid {
    // Image uses Cookie Cutter's protected, wiped pixel storage. No screenshot files or
    // unaccounted full-resolution copies are created by this detector.
    image: Image,
    bounds: Rect<GlobalLogical>,
    _memory: ImageMemoryReservation,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BoxPixels {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

impl Grid {
    fn sample(
        output: &CapturedOutput,
        bounds: Rect<GlobalLogical>,
        memory: &ImageMemoryBudget,
        deadline: Instant,
    ) -> Option<Self> {
        let step = 1.5_f64.max(bounds.width().max(bounds.height()) / f64::from(MAX_GRID_SIDE));
        Self::sample_at_step(output, bounds, memory, deadline, step)
    }
    fn sample_at_step(
        output: &CapturedOutput,
        bounds: Rect<GlobalLogical>,
        memory: &ImageMemoryBudget,
        deadline: Instant,
        step: f64,
    ) -> Option<Self> {
        let w = ((bounds.width() / step).ceil() as u32).min(MAX_GRID_SIDE);
        let h = ((bounds.height() / step).ceil() as u32).min(MAX_GRID_SIDE);
        if w < 2 || h < 2 {
            return None;
        }
        let bytes = protected_mapping_allocation_bytes(u64::from(w) * u64::from(h) * 4)?;
        let reservation = memory.try_reserve(bytes).ok()?;
        let mut image = Image::transparent(w, h).ok()?;
        let transform = output.snapshot.global_to_capture().ok()?;
        for y in 0..h {
            if Instant::now() >= deadline {
                return None;
            }
            for x in 0..w {
                let global = Point::new(
                    bounds.min.x + (f64::from(x) + 0.5) * bounds.width() / f64::from(w),
                    bounds.min.y + (f64::from(y) + 0.5) * bounds.height() / f64::from(h),
                );
                let pixel = transform.transform_point(global);
                let rgba = output
                    .image
                    .pixel(pixel.x.floor() as u32, pixel.y.floor() as u32)?;
                image.set_pixel(x, y, rgba);
            }
        }
        Some(Self {
            image,
            bounds,
            _memory: reservation,
        })
    }

    #[cfg(test)]
    fn regions(&self, memory: &ImageMemoryBudget, deadline: Instant) -> Vec<Rect<GlobalLogical>> {
        self.detect(memory, deadline).0
    }
    #[allow(clippy::type_complexity)]
    fn detect(
        &self,
        memory: &ImageMemoryBudget,
        deadline: Instant,
    ) -> (Vec<Rect<GlobalLogical>>, Vec<Vec<Rect<GlobalLogical>>>) {
        // Reserve some of the per-capture budget for broad layout groups.
        let now = Instant::now();
        let content_deadline = now + deadline.saturating_duration_since(now) * 2 / 3;
        let content = self.content(memory, content_deadline);
        let groups = content
            .sibling_groups
            .iter()
            .map(|g| g.iter().map(|b| self.to_global(*b)).collect())
            .collect();
        let atoms: Vec<_> = content
            .media
            .iter()
            .chain(&content.cards)
            .chain(&content.text)
            .chain(&content.avatars)
            .copied()
            .collect();
        let layouts = self.layouts(&atoms, memory, deadline);
        let mut regions: Vec<_> = content
            .boxes()
            .chain(layouts)
            .map(|b| self.to_global(b))
            .collect();
        regions.extend(self.panels(deadline));
        regions.sort_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height())));
        regions.dedup();
        (regions, groups)
    }

    fn panels(&self, deadline: Instant) -> Vec<Rect<GlobalLogical>> {
        let mut pending = vec![(
            BoxPixels {
                x: 0,
                y: 0,
                w: self.image.width(),
                h: self.image.height(),
            },
            0,
        )];
        let mut result = Vec::new();
        while let Some((area, depth)) = pending.pop() {
            if depth >= MAX_DEPTH || Instant::now() >= deadline {
                continue;
            }
            let Some((vertical, offset)) = self.best_split(area, deadline) else {
                continue;
            };
            let (first, second) = if vertical {
                (
                    BoxPixels { w: offset, ..area },
                    BoxPixels {
                        x: area.x + offset,
                        w: area.w - offset,
                        ..area
                    },
                )
            } else {
                (
                    BoxPixels { h: offset, ..area },
                    BoxPixels {
                        y: area.y + offset,
                        h: area.h - offset,
                        ..area
                    },
                )
            };
            for child in [first, second] {
                result.push(self.to_global(child));
                pending.push((child, depth + 1));
            }
        }
        result
    }

    fn to_global(&self, area: BoxPixels) -> Rect<GlobalLogical> {
        let sx = self.bounds.width() / f64::from(self.image.width());
        let sy = self.bounds.height() / f64::from(self.image.height());
        Rect {
            min: Point::new(
                self.bounds.min.x + f64::from(area.x) * sx,
                self.bounds.min.y + f64::from(area.y) * sy,
            ),
            max: Point::new(
                self.bounds.min.x + f64::from(area.x + area.w) * sx,
                self.bounds.min.y + f64::from(area.y + area.h) * sy,
            ),
        }
    }

    fn best_split(&self, area: BoxPixels, deadline: Instant) -> Option<(bool, u32)> {
        let mut best = None;
        let mut best_score = 0.;
        for vertical in [false, true] {
            let (length, span, minimum) = if vertical {
                (
                    area.w,
                    area.h,
                    (MIN_WIDTH * f64::from(self.image.width()) / self.bounds.width()).ceil() as u32,
                )
            } else {
                (
                    area.h,
                    area.w,
                    (MIN_HEIGHT * f64::from(self.image.height()) / self.bounds.height()).ceil()
                        as u32,
                )
            };
            let minimum = minimum.max(3);
            if length < minimum * 2 || span < 5 {
                continue;
            }
            for offset in minimum..=length - minimum {
                if Instant::now() >= deadline {
                    return best;
                }
                let mut hits = 0_u32;
                let mut contrast = 0_u32;
                let mut direction = [0_i32; 3];
                for along in 1..span - 1 {
                    let at = |side: u32, delta: i32| {
                        let a = along.saturating_add_signed(delta);
                        let (x, y) = if vertical {
                            (area.x + side, area.y + a)
                        } else {
                            (area.x + a, area.y + side)
                        };
                        self.image.pixel(x, y).unwrap_or([0; 4])
                    };
                    let left = at(offset - 1, 0);
                    let right = at(offset, 0);
                    let distance = color_distance(left, right);
                    // Require a sustained, locally smooth edge. Glyphs, textured
                    // photographs and soft gradients generally fail this test.
                    if left[3] < 250
                        || right[3] < 250
                        || distance < 4
                        || color_distance(left, at(offset - 1, -1)) > 10
                        || color_distance(left, at(offset - 1, 1)) > 10
                        || color_distance(right, at(offset, -1)) > 10
                        || color_distance(right, at(offset, 1)) > 10
                    {
                        continue;
                    }
                    hits += 1;
                    contrast += u32::from(distance);
                    for channel in 0..3 {
                        direction[channel] += i32::from(right[channel]) - i32::from(left[channel]);
                    }
                }
                let coverage = f64::from(hits) / f64::from(span - 2);
                if coverage < 0.72 || hits == 0 {
                    continue;
                }
                let consistent = direction
                    .into_iter()
                    .map(i32::unsigned_abs)
                    .max()
                    .unwrap_or(0);
                if f64::from(consistent) < f64::from(contrast) * 0.7 {
                    continue;
                }
                // Favor boundaries spanning the whole current panel first, so
                // a full-width toolbar is separated before the sidebar below it.
                let score = coverage * 1000. + f64::from(contrast) / f64::from(hits) * 0.1;
                if score > best_score {
                    best_score = score;
                    best = Some((vertical, offset));
                }
            }
        }
        best
    }
}

fn color_distance(a: [u8; 4], b: [u8; 4]) -> u8 {
    (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::super::{LookupPublisher, LookupUpdate, Snapshot, enrich};
    use super::*;
    #[cfg(unix)]
    use crate::PreparedCapture;
    use cookie_cutter_core::{ColorDescription, OutputSnapshot, OutputTransform};
    use std::time::Duration;

    fn bounded_proposals(limits: &LimitsConfig, expired: bool) -> Vec<usize> {
        let output = output(OutputTransform::Normal, 120, panel_color);
        let rect = output.snapshot.logical_rect;
        let windows = [-300., 20.]
            .into_iter()
            .enumerate()
            .map(|(index, x)| (index, Rect::from_xywh(x, 50., 320., 480.).unwrap()));
        let mut clients = Vec::new();
        let deadline = if expired {
            Instant::now()
        } else {
            Instant::now() + Duration::from_secs(5)
        };
        analyze(
            windows,
            &[(&output, rect)],
            &ImageMemoryBudget::new(16 * 1024 * 1024),
            deadline,
            limits,
            |index, batch| {
                clients.extend(std::iter::repeat_n(index, batch.bounds.len()));
                true
            },
        );
        clients
    }
    #[test]
    fn configured_section_counts_bound_published_suggestions_across_windows() {
        let limits = LimitsConfig {
            maximum_easy_section_selection_sections: 1,
            ..Default::default()
        };
        assert_eq!(bounded_proposals(&limits, false).len(), 1);
    }
    #[test]
    fn configured_window_count_limits_inspection_and_expired_budget_publishes_nothing() {
        let limits = LimitsConfig {
            maximum_easy_section_selection_windows: 1,
            ..Default::default()
        };
        let clients = bounded_proposals(&limits, false);
        assert!(!clients.is_empty());
        assert!(clients.iter().all(|client| *client == clients[0]));
        let all = bounded_proposals(&LimitsConfig::default(), false);
        assert_eq!(
            all.iter().collect::<std::collections::HashSet<_>>().len(),
            2
        );
        assert!(bounded_proposals(&limits, true).is_empty());
    }
    #[test]
    fn shared_desktop_keeps_suggestions_on_visible_monitor_slices() {
        let desktop = output(OutputTransform::Normal, 120, panel_color);
        let left = Rect::from_xywh(-300., 50., 300., 480.).unwrap();
        let right = Rect::from_xywh(40., 50., 300., 480.).unwrap();
        let mut batches = Vec::new();
        let budget = ImageMemoryBudget::new(16 * 1024 * 1024);
        analyze(
            [(0, desktop.snapshot.logical_rect)],
            &[(&desktop, left), (&desktop, right)],
            &budget,
            Instant::now() + Duration::from_secs(5),
            &LimitsConfig::default(),
            |_, batch| {
                batches.push(batch.bounds);
                true
            },
        );
        assert_eq!(batches.len(), 2);
        for (regions, monitor) in batches.iter().zip([left, right]) {
            assert!(!regions.is_empty());
            assert!(regions.iter().all(|&r| r.intersection(monitor) == Some(r)));
        }
        assert_eq!(budget.in_use(), 0);
    }

    fn output(
        transform: OutputTransform,
        scale: u32,
        color: impl Fn(f64, f64) -> [u8; 4],
    ) -> CapturedOutput {
        let (w, h) = if transform.swaps_axes() {
            (480 * scale / 120, 640 * scale / 120)
        } else {
            (640 * scale / 120, 480 * scale / 120)
        };
        let snapshot = OutputSnapshot::new(
            "test",
            Rect::from_xywh(-300., 50., 640., 480.).unwrap(),
            w,
            h,
            transform,
            scale,
            ColorDescription::Srgb,
        )
        .unwrap();
        let mut image = Image::transparent(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let p = snapshot
                    .capture_to_global
                    .transform_point(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
                image.set_pixel(x, y, color(p.x + 300., p.y - 50.));
            }
        }
        CapturedOutput::new(snapshot, image).unwrap()
    }
    fn panel_color(x: f64, y: f64) -> [u8; 4] {
        let v = if y < 48. {
            85
        } else if x < 160. {
            24
        } else if x < 480. {
            64
        } else {
            100
        };
        [v, v, v, 255]
    }
    fn detect(output: &CapturedOutput) -> Vec<Rect<GlobalLogical>> {
        let budget = ImageMemoryBudget::new(2 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(5);
        Grid::sample(output, output.snapshot.logical_rect, &budget, deadline)
            .unwrap()
            .panels(deadline)
    }
    // Optional offline diagnostic: only reads a caller-supplied image and prints
    // geometry. Personal screenshots are never included in repository fixtures.
    #[cfg(unix)]
    #[test]
    #[ignore = "set COOKIE_CUTTER_VISUAL_FIXTURE to a local screenshot"]
    fn inspect_visual_fixture() {
        let path = std::env::var("COOKIE_CUTTER_VISUAL_FIXTURE").unwrap();
        let pixbuf = gdk_pixbuf::Pixbuf::from_file(path).unwrap();
        let (w, h) = (pixbuf.width() as u32, pixbuf.height() as u32);
        let data = pixbuf.read_pixel_bytes();
        let bytes = data.as_ref();
        let mut image = Image::transparent(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let at = y as usize * pixbuf.rowstride() as usize
                    + x as usize * pixbuf.n_channels() as usize;
                let alpha = if pixbuf.has_alpha() {
                    bytes[at + 3]
                } else {
                    255
                };
                image.set_pixel(x, y, [bytes[at], bytes[at + 1], bytes[at + 2], alpha]);
            }
        }
        let snapshot = OutputSnapshot::new(
            "fixture",
            Rect::from_xywh(0., 0., f64::from(w), f64::from(h)).unwrap(),
            w,
            h,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let output = CapturedOutput::new(snapshot, image).unwrap();
        let budget = ImageMemoryBudget::new(16 * 1024 * 1024);
        let started = Instant::now();
        let deadline = started + Duration::from_secs(1);
        let grid = if let Ok(step) = std::env::var("COOKIE_CUTTER_VISUAL_SAMPLE_STEP") {
            let step: f64 = step.parse().unwrap();
            assert!(step.is_finite() && step >= 1.5);
            Grid::sample_at_step(
                &output,
                output.snapshot.logical_rect,
                &budget,
                deadline,
                step,
            )
            .unwrap()
        } else {
            Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap()
        };
        let content = grid.content(&budget, deadline);
        let atoms: Vec<_> = content
            .media
            .iter()
            .chain(&content.cards)
            .chain(&content.text)
            .chain(&content.avatars)
            .copied()
            .collect();
        let layouts = grid.layouts(&atoms, &budget, deadline);
        let panels: Vec<_> = grid
            .panels(deadline)
            .iter()
            .map(|r| [r.min.x, r.min.y, r.width(), r.height()])
            .collect();
        let boxes = |boxes: &[BoxPixels]| {
            boxes
                .iter()
                .map(|b| {
                    let r = grid.to_global(*b);
                    [r.min.x, r.min.y, r.width(), r.height()]
                })
                .collect::<Vec<_>>()
        };
        println!(
            "VISUAL_FIXTURE {}",
            serde_json::json!({
                "media": boxes(&content.media), "avatars": boxes(&content.avatars), "text": boxes(&content.text),
                "cards": boxes(&content.cards), "surfaces": boxes(&content.surfaces), "layouts": boxes(&layouts), "panels": panels,
                "elapsed_ms": started.elapsed().as_secs_f64() * 1000., "scratch_bytes": budget.high_water(),
            })
        );
    }

    #[test]
    fn aligned_terminal_columns_select_the_complete_command_and_output() {
        for scale in [120, 180] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, scale, |x, y| {
                    let command = (12. ..262.).contains(&x) && (20. ..32.).contains(&y);
                    let first = (42. ..52.).contains(&y)
                        && [(20., 108.), (130., 210.), (236., 306.)]
                            .iter()
                            .any(|(a, b)| (*a..*b).contains(&x));
                    let second = (60. ..70.).contains(&y)
                        && [(12., 108.), (122., 306.)]
                            .iter()
                            .any(|(a, b)| (*a..*b).contains(&x));
                    let names = ((370. ..604.).contains(&x) && (42. ..54.).contains(&y))
                        || ((370. ..554.).contains(&x) && (60. ..72.).contains(&y));
                    let next_command = (12. ..280.).contains(&x) && (180. ..194.).contains(&y);
                    if (command || first || second || names || next_command) && x as u32 % 8 < 5 {
                        [224, 224, 224, 255]
                    } else {
                        [43, 30, 21, 255]
                    }
                });
                let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                let deadline = Instant::now() + Duration::from_secs(5);
                let grid =
                    Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
                let targets: Vec<_> = grid
                    .regions(&budget, deadline)
                    .into_iter()
                    .map(|bounds| RegionTarget {
                        bounds,
                        hit_bounds: bounds,
                        section: true,
                        sibling_group: None,
                    })
                    .collect();
                let global = |x, y| Point::new(x - 300., y + 50.);
                for point in [
                    global(30., 47.),
                    global(270., 47.),
                    global(450., 65.),
                    global(335., 50.),
                ] {
                    let selected = cookie_cutter_editor_protocol::region_target_at(
                        &targets,
                        &[output.snapshot.logical_rect],
                        point,
                    )
                    .unwrap();
                    assert!(
                        selected.contains(global(20., 22.)),
                        "missing command: {selected:?}"
                    );
                    assert!(
                        selected.contains(global(600., 50.)),
                        "missing final column: {selected:?}"
                    );
                    assert!(
                        selected.contains(global(550., 70.)),
                        "missing last row: {selected:?}"
                    );
                    assert!(
                        selected.min.x >= -293.
                            && selected.max.x <= 308.
                            && selected.min.y >= 65.
                            && selected.max.y <= 127.,
                        "includes blank space or next command: {selected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fragmented_message_header_emoji_link_and_attachment_form_one_crop() {
        for scale in [120, 180] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, scale, |x, y| {
                    let avatar = (20. ..60.).contains(&x)
                        && ((20. ..60.).contains(&y) || (190. ..230.).contains(&y));
                    let peer = (350. ..390.).contains(&x) && (20. ..60.).contains(&y);
                    let attachment = (76. ..146.).contains(&x) && (66. ..148.).contains(&y);
                    if avatar || peer || attachment {
                        return if (x as u32 / 5 + y as u32 / 5).is_multiple_of(2) {
                            [160, 40, 80, 255]
                        } else {
                            [40, 140, 200, 255]
                        };
                    }
                    if (146. ..164.).contains(&x) && (42. ..60.).contains(&y) {
                        return [240, 170, 30, 255];
                    }
                    if (178. ..210.).contains(&x) && (22. ..36.).contains(&y) {
                        return [80, 80, 80, 255];
                    }
                    // A timestamp may be one connected component and have no
                    // standalone text proposal. It still belongs to the header.
                    if (222. ..250.).contains(&x) && (26. ..34.).contains(&y) {
                        return [180, 180, 180, 255];
                    }
                    let text = ((76. ..160.).contains(&x) && (24. ..34.).contains(&y))
                        || ((76. ..132.).contains(&x) && (46. ..56.).contains(&y))
                        || ((178. ..330.).contains(&x) && (44. ..56.).contains(&y))
                        || ((76. ..200.).contains(&x) && (196. ..212.).contains(&y))
                        || ((406. ..520.).contains(&x) && (26. ..56.).contains(&y));
                    if text && x as u32 % 8 < 5 {
                        return [220, 220, 220, 255];
                    }
                    [48, 48, 48, 255]
                });
                let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                let deadline = Instant::now() + Duration::from_secs(5);
                let grid =
                    Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
                let targets: Vec<_> = grid
                    .regions(&budget, deadline)
                    .into_iter()
                    .map(|bounds| RegionTarget {
                        bounds,
                        hit_bounds: bounds,
                        section: true,
                        sibling_group: None,
                    })
                    .collect();
                let global = |x, y| Point::new(x - 300., y + 50.);
                let selected = cookie_cutter_editor_protocol::region_target_at(
                    &targets,
                    &[output.snapshot.logical_rect],
                    global(67., 40.),
                )
                .unwrap();
                for point in [
                    global(30., 30.),
                    global(248., 30.),
                    global(326., 50.),
                    global(100., 130.),
                ] {
                    assert!(
                        selected.contains(point),
                        "missing message component at {point:?}: {selected:?}"
                    );
                }
                assert!(
                    selected.max.x <= 34. && selected.max.y <= 201.,
                    "included neighboring message: {selected:?}"
                );
            }
        }
    }

    #[test]
    fn text_crop_preserves_thin_descenders_at_coarse_and_fractional_scales() {
        for scale in [120, 180] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, scale, |x, y| {
                    let body = (80. ..200.).contains(&x)
                        && (52. ..68.).contains(&y)
                        && (x as u32 - 80) % 16 < 8;
                    // Thin tails detached by sampling/antialiasing beneath two
                    // letters. The crop must include their bottommost pixels.
                    let tail = ((116. ..120.).contains(&x) || (164. ..168.).contains(&x))
                        && (72. ..76.).contains(&y);
                    let next_line = (80. ..200.).contains(&x)
                        && (108. ..120.).contains(&y)
                        && (x as u32 - 80) % 16 < 8;
                    if body || tail || next_line {
                        [230, 230, 230, 255]
                    } else {
                        [48, 48, 48, 255]
                    }
                });
                for step in [1.5, 2.5, 3., 4.] {
                    let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let grid = Grid::sample_at_step(
                        &output,
                        output.snapshot.logical_rect,
                        &budget,
                        deadline,
                        step,
                    )
                    .unwrap();
                    let targets: Vec<_> = grid
                        .regions(&budget, deadline)
                        .into_iter()
                        .map(|bounds| RegionTarget {
                            bounds,
                            hit_bounds: bounds,
                            section: true,
                            sibling_group: None,
                        })
                        .collect();
                    let selected = cookie_cutter_editor_protocol::region_target_at(
                        &targets,
                        &[output.snapshot.logical_rect],
                        Point::new(100. - 300., 60. + 50.),
                    )
                    .unwrap();
                    assert!(
                        selected.contains(Point::new(118. - 300., 75.5 + 50.)),
                        "step={step}: {selected:?}"
                    );
                    assert!(
                        selected.contains(Point::new(166. - 300., 75.5 + 50.)),
                        "step={step}: {selected:?}"
                    );
                    assert!(selected.max.y <= 132., "included next line: {selected:?}");
                }
            }
        }
    }

    #[test]
    fn coarse_message_sampling_keeps_attachment_caption_out_of_sidebar() {
        for scale in [120, 180] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, scale, |x, y| {
                    let avatar = (20. ..60.).contains(&x) && (44. ..84.).contains(&y);
                    let attachment = (76. ..300.).contains(&x) && (92. ..340.).contains(&y);
                    let member = (552. ..588.).contains(&x) && (44. ..80.).contains(&y);
                    if avatar || attachment || member {
                        return if (x as u32 / 8 + y as u32 / 8).is_multiple_of(2) {
                            [160, 40, 80, 255]
                        } else {
                            [40, 140, 200, 255]
                        };
                    }
                    // The reply and header touch after sampling. The body has
                    // a short first word that cannot form a text target alone.
                    let text = ((76. ..180.).contains(&x) && (20. ..58.).contains(&y))
                        || (((76. ..98.).contains(&x) || (120. ..248.).contains(&x))
                            && (70. ..80.).contains(&y))
                        || ((76. ..160.).contains(&x) && (356. ..366.).contains(&y))
                        || ((600. ..636.).contains(&x) && (44. ..76.).contains(&y));
                    if text && x as u32 % 8 < 5 {
                        return [220, 220, 220, 255];
                    }
                    if y < 2. || ((8. ..10.).contains(&y) && x < 540.) {
                        return [190, 60, 60, 255];
                    }
                    [48, 48, 48, 255]
                });
                for step in [2.5, 3., 4.] {
                    let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let grid = Grid::sample_at_step(
                        &output,
                        output.snapshot.logical_rect,
                        &budget,
                        deadline,
                        step,
                    )
                    .unwrap();
                    let targets: Vec<_> = grid
                        .regions(&budget, deadline)
                        .into_iter()
                        .map(|bounds| RegionTarget {
                            bounds,
                            hit_bounds: bounds,
                            section: true,
                            sibling_group: None,
                        })
                        .collect();
                    let global = |x, y| Point::new(x - 300., y + 50.);
                    for hover in [global(66., 72.), global(70., 352.)] {
                        let selected = cookie_cutter_editor_protocol::region_target_at(
                            &targets,
                            &[output.snapshot.logical_rect],
                            hover,
                        )
                        .unwrap();
                        for point in [
                            global(30., 50.),
                            global(240., 76.),
                            global(290., 330.),
                            global(150., 360.),
                        ] {
                            assert!(selected.contains(point), "step={step}: {selected:?}");
                        }
                        assert!(
                            selected.max.x <= 4. && selected.max.y <= 422.,
                            "extended beyond message at step={step}: {selected:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn chat_rows_include_their_avatar_and_preview_without_blank_space_or_next_message() {
        let output = output(OutputTransform::Normal, 180, |x, y| {
            let avatar = (20. ..60.).contains(&x)
                && ((30. ..70.).contains(&y) || (200. ..240.).contains(&y));
            let image = (76. ..300.).contains(&x) && (82. ..164.).contains(&y);
            if avatar || image {
                return if (x as u32 / 5 + y as u32 / 5).is_multiple_of(2) {
                    [180, 40, 80, 255]
                } else {
                    [40, 130, 200, 255]
                };
            }
            if (76. ..370.).contains(&x)
                && ((34. ..66.).contains(&y) || (202. ..234.).contains(&y))
                && x as u32 % 8 < 5
                && y as u32 % 16 < 10
            {
                return [230, 230, 230, 255];
            }
            [48, 48, 48, 255]
        });
        let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(5);
        let grid = Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
        let content = grid.content(&budget, deadline);
        let first = content
            .cards
            .iter()
            .map(|b| grid.to_global(*b))
            .find(|r| {
                r.contains(Point::new(30. - 300., 40. + 50.))
                    && r.contains(Point::new(200. - 300., 130. + 50.))
            })
            .unwrap();
        assert!(first.max.y <= 216. && first.max.x <= 72., "{first:?}");
        assert!(!content.cards.iter().any(|b| {
            let r = grid.to_global(*b);
            r.contains(Point::new(200. - 300., 130. + 50.))
                && r.contains(Point::new(200. - 300., 210. + 50.))
        }));
        let second = content
            .cards
            .iter()
            .map(|b| grid.to_global(*b))
            .find(|r| {
                r.contains(Point::new(30. - 300., 210. + 50.))
                    && r.contains(Point::new(200. - 300., 210. + 50.))
            })
            .unwrap();
        assert!(second.max.y <= 292. && second.max.x <= 72., "{second:?}");
    }

    #[test]
    fn compact_tags_filter_strips_and_profile_rows_are_selectable_in_their_gaps() {
        for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
            let output = output(transform, 180, |x, y| {
                if (20. ..38.).contains(&y)
                    && ((20. ..50.).contains(&x) || (55. ..79.).contains(&x))
                {
                    return [48, 48, 48, 255];
                }
                if (60. ..92.).contains(&y)
                    && ((20. ..60.).contains(&x)
                        || (70. ..160.).contains(&x)
                        || (170. ..230.).contains(&x))
                {
                    return [240, 240, 240, 255];
                }
                if (20. ..116.).contains(&x) && (130. ..226.).contains(&y) {
                    return if (x as u32 / 5 + y as u32 / 5).is_multiple_of(2) {
                        [180, 40, 80, 255]
                    } else {
                        [40, 130, 200, 255]
                    };
                }
                if (240. ..530.).contains(&x)
                    && (148. ..198.).contains(&y)
                    && x as u32 % 8 < 5
                    && y as u32 % 18 < 10
                {
                    return [220, 220, 220, 255];
                }
                if (552. ..622.).contains(&x) && (158. ..190.).contains(&y) {
                    return [48, 48, 48, 255];
                }
                [15, 15, 15, 255]
            });
            let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
            let deadline = Instant::now() + Duration::from_secs(5);
            let grid =
                Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
            let (regions, groups) = grid.detect(&budget, deadline);
            assert_eq!(groups.len(), 2);
            let targets: Vec<_> = regions
                .iter()
                .map(|bounds| RegionTarget {
                    bounds: *bounds,
                    hit_bounds: *bounds,
                    section: true,
                    sibling_group: None,
                })
                .collect();
            for (point, width, height) in [
                (Point::<GlobalLogical>::new(52., 27.), 59., 18.),
                (Point::new(65., 76.), 210., 32.),
                (Point::new(180., 170.), 602., 96.),
            ] {
                let bounds = cookie_cutter_editor_protocol::region_target_at(
                    &targets,
                    &[output.snapshot.logical_rect],
                    Point::new(point.x - 300., point.y + 50.),
                )
                .unwrap();
                assert!(
                    (bounds.width() - width).abs() < 3. && (bounds.height() - height).abs() < 3.,
                    "{bounds:?}"
                );
            }
        }
    }

    #[test]
    fn tight_controls_small_previews_and_long_captions_survive_sampling() {
        for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
            let output = output(transform, 180, |x, y| {
                if (20. ..220.).contains(&x) && (40. ..82.).contains(&y) {
                    return [40, 40, 40, 255];
                }
                if (20. ..98.).contains(&x) && (150. ..228.).contains(&y) {
                    return if (x as u32 / 5 + y as u32 / 5).is_multiple_of(2) {
                        [180, 40, 80, 255]
                    } else {
                        [40, 130, 200, 255]
                    };
                }
                if (110. ..620.).contains(&x) && (160. ..172.).contains(&y) && x as u32 % 8 < 5 {
                    return [220, 220, 220, 255];
                }
                [15, 15, 15, 255]
            });
            let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
            let deadline = Instant::now() + Duration::from_secs(5);
            let grid =
                Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
            let content = grid.content(&budget, deadline);
            let local = |b| {
                let r = grid.to_global(b);
                (r.min.x + 300., r.min.y - 50., r.width(), r.height())
            };
            assert!(
                content.surfaces.iter().any(|b| {
                    let (x, y, w, h) = local(*b);
                    (x - 20.).abs() < 2.
                        && (y - 40.).abs() < 2.
                        && (w - 200.).abs() < 2.
                        && (h - 42.).abs() < 2.
                }),
                "pill bounds: {:?}",
                content.surfaces
            );
            assert!(
                content.media.iter().any(|b| {
                    let (x, y, w, h) = local(*b);
                    (x - 20.).abs() < 2.
                        && (y - 150.).abs() < 2.
                        && (w - 78.).abs() < 2.
                        && (h - 78.).abs() < 2.
                }),
                "small preview: {:?}",
                content.media
            );
            assert!(
                content.text.iter().any(|b| {
                    let (x, y, w, h) = local(*b);
                    x <= 112. && x + w >= 619. && y < 160. && y + h >= 172.
                }),
                "whole padded caption: {:?}",
                content.text
            );
            assert!(
                content.cards.iter().any(|b| {
                    let (x, y, w, h) = local(*b);
                    x < 22. && x + w >= 619. && y < 152. && y + h >= 227.
                }),
                "whole image/text group: {:?}",
                content.cards
            );
        }
    }

    #[test]
    fn subtle_header_boundaries_are_separate_from_the_blank_body() {
        let output = output(OutputTransform::Normal, 180, |_, y| {
            let value = if y < 32. {
                44
            } else if y < 82. {
                48
            } else {
                52
            };
            [value, value, value, 255]
        });
        let regions = detect(&output);
        assert!(
            regions
                .iter()
                .any(|r| (r.min.y - 50.).abs() < 2. && (r.height() - 32.).abs() < 2.),
            "{regions:?}"
        );
        assert!(
            regions
                .iter()
                .any(|r| (r.min.y - 82.).abs() < 2. && (r.height() - 50.).abs() < 2.),
            "{regions:?}"
        );
    }

    #[test]
    fn finds_media_text_and_combined_cards_without_reading_text() {
        for background in [15, 240] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, 180, |x, y| {
                    // A letterboxed video, plus two recommendation thumbnails.
                    let video = (20. ..380.).contains(&x) && (50. ..254.).contains(&y);
                    let thumb = (400. ..520.).contains(&x)
                        && ((50. ..118.).contains(&y) || (150. ..218.).contains(&y));
                    if video && !(40. ..360.).contains(&x) {
                        return [0, 0, 0, 255];
                    }
                    if video || thumb {
                        return if (x as u32 / 9 + y as u32 / 7).is_multiple_of(2) {
                            [150, 40, 80, 255]
                        } else {
                            [40, 130, 200, 255]
                        };
                    }
                    let title = (532. ..628.).contains(&x)
                        && ((52. ..100.).contains(&y) || (152. ..200.).contains(&y));
                    let caption = (20. ..332.).contains(&x) && (270. ..300.).contains(&y);
                    if (title || caption) && x as u32 % 8 < 5 && y as u32 % 16 < 10 {
                        let ink = if background == 15 { 230 } else { 20 };
                        return [ink, ink, ink, 255];
                    }
                    [background, background, background, 255]
                });
                let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                let deadline = Instant::now() + Duration::from_secs(5);
                let grid =
                    Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
                let content = grid.content(&budget, deadline);
                let contains = |boxes: &[BoxPixels], x, y| {
                    boxes.iter().any(|b| {
                        let r = grid.to_global(*b);
                        r.contains(Point::new(x - 300., y + 50.))
                    })
                };
                assert_eq!(content.media.len(), 3, "{:?}", content.media);
                assert!(
                    contains(&content.media, 25., 100.),
                    "letterbox belongs to video"
                );
                assert!(contains(&content.text, 560., 75.));
                assert!(contains(&content.text, 560., 175.));
                for y in [75., 175.] {
                    assert!(
                        content.cards.iter().any(|b| {
                            let r = grid.to_global(*b);
                            r.contains(Point::new(450. - 300., y + 50.))
                                && r.contains(Point::new(560. - 300., y + 50.))
                        }),
                        "missing combined card: {:?}",
                        content.cards
                    );
                }
                assert!(
                    !contains(&content.text, 100., 100.),
                    "picture details are not page text"
                );
            }
        }
    }

    #[test]
    fn indented_titles_include_their_own_avatar_and_gap_targets_the_complete_card() {
        use cookie_cutter_editor_protocol::{
            RegionTarget, region_target_at, region_target_at_with_sections,
        };
        for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
            let output = output(transform, 180, |x, y| {
                let thumbnail = (20. ..156.).contains(&y)
                    && ((20. ..260.).contains(&x) || (300. ..540.).contains(&x));
                let lower_thumbnail = (300. ..436.).contains(&y) && (20. ..260.).contains(&x);
                if thumbnail || lower_thumbnail {
                    return if (x as u32 / 8 + y as u32 / 7).is_multiple_of(2) {
                        [160, 40, 80, 255]
                    } else {
                        [40, 140, 200, 255]
                    };
                }
                let left_avatar = (x - 38.).powi(2) + (y - 186.).powi(2) < 18_f64.powi(2);
                let right_avatar = (x - 318.).powi(2) + (y - 186.).powi(2) < 18_f64.powi(2);
                if left_avatar {
                    let v = if (x as u32 / 3 + y as u32 / 3).is_multiple_of(2) {
                        80
                    } else {
                        190
                    };
                    return [v, v, v, 255];
                }
                if right_avatar {
                    return [140, 40, 190, 255];
                }
                let title = (170. ..205.).contains(&y)
                    && ((68. ..240.).contains(&x) || (348. ..520.).contains(&x));
                if title && x as u32 % 8 < 5 && y as u32 % 16 < 10 {
                    return [230, 230, 230, 255];
                }
                [15, 15, 15, 255]
            });
            let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
            let deadline = Instant::now() + Duration::from_secs(5);
            let grid =
                Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
            let targets: Vec<_> = grid
                .regions(&budget, deadline)
                .into_iter()
                .map(|bounds| RegionTarget {
                    sibling_group: None,
                    section: true,
                    bounds,
                    hit_bounds: bounds,
                })
                .collect();
            let desktop = output.snapshot.logical_rect;
            let global = |x, y| Point::new(x - 300., y + 50.);
            let title = region_target_at(&targets, &[desktop], global(120., 180.)).unwrap();
            assert!(
                title.contains(global(38., 186.)),
                "own avatar missing from title: {title:?}"
            );
            assert!(
                !title.contains(global(318., 186.)),
                "neighbor avatar entered title: {title:?}"
            );
            let neighbor = region_target_at(&targets, &[desktop], global(400., 180.)).unwrap();
            assert!(neighbor.contains(global(318., 186.)));
            assert!(!neighbor.contains(global(38., 186.)));
            for x in [25., 130., 245.] {
                let card = region_target_at(&targets, &[desktop], global(x, 162.)).unwrap();
                assert!(
                    card.contains(global(140., 80.))
                        && card.contains(global(120., 180.))
                        && card.contains(global(38., 186.)),
                    "gap did not select complete card: {card:?}"
                );
                assert!(
                    !card.contains(global(318., 186.)) && !card.contains(global(140., 350.)),
                    "neighboring card was included: {card:?}"
                );
            }
            let mut bypass = targets.clone();
            bypass.push(RegionTarget {
                sibling_group: None,
                section: false,
                bounds: desktop,
                hit_bounds: desktop,
            });
            assert_eq!(
                region_target_at_with_sections(&bypass, &[desktop], global(130., 162.), false),
                Some(desktop)
            );
        }
    }

    #[test]
    fn detects_sidebar_toolbar_and_list_groups_on_shared_backgrounds() {
        use cookie_cutter_editor_protocol::{RegionTarget, region_target_at};
        for background in [15, 240] {
            for transform in [OutputTransform::Normal, OutputTransform::Rotate90] {
                let output = output(transform, 180, |x, y| {
                    let ink = if background == 15 { 225 } else { 25 };
                    // Header and sidebar share the same background as content.
                    let header = (14. ..36.).contains(&y)
                        && ((12. ..140.).contains(&x) || (260. ..510.).contains(&x));
                    let nav = (76. ..410.).contains(&y)
                        && ((y as u32 - 76) % 38 < 12)
                        && ((14. ..32.).contains(&x) || (46. ..144.).contains(&x));
                    if (header || nav) && x as u32 % 8 < 5 {
                        return [ink, ink, ink, 255];
                    }
                    let image = ((70. ..176.).contains(&y) || (266. ..372.).contains(&y))
                        && ((190. ..368.).contains(&x) || (400. ..618.).contains(&x));
                    if image {
                        return if (x as u32 / 9 + y as u32 / 7).is_multiple_of(2) {
                            [160, 40, 80, 255]
                        } else {
                            [40, 140, 200, 255]
                        };
                    }
                    let caption = ((190. ..223.).contains(&y) || (388. ..421.).contains(&y))
                        && ((200. ..356.).contains(&x) || (408. ..608.).contains(&x));
                    if caption && x as u32 % 8 < 5 && y as u32 % 16 < 10 {
                        return [ink, ink, ink, 255];
                    }
                    [background, background, background, 255]
                });
                let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
                let deadline = Instant::now() + Duration::from_secs(5);
                let grid =
                    Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
                let regions = grid.regions(&budget, deadline);
                let sidebar = regions
                    .iter()
                    .copied()
                    .find(|b| {
                        (b.min.x + 300.).abs() < 0.01
                            && (40. ..90.).contains(&(b.min.y - 50.))
                            && (125. ..190.).contains(&b.width())
                            && (b.max.y - 530.).abs() < 0.01
                    })
                    .expect("sidebar separated from header and main grid");
                let targets: Vec<_> = regions
                    .into_iter()
                    .map(|bounds| RegionTarget {
                        sibling_group: None,
                        section: true,
                        bounds,
                        hit_bounds: bounds,
                    })
                    .collect();
                let desktop = output.snapshot.logical_rect;
                assert!(
                    (80..460)
                        .step_by(4)
                        .any(|y| (2..142).step_by(4).any(|x| region_target_at(
                            &targets,
                            &[desktop],
                            Point::new(f64::from(x) - 300., f64::from(y) + 50.)
                        ) == Some(sidebar))),
                    "sidebar exists but cannot be selected"
                );
                // New layout options must not steal the image/caption gap.
                let card =
                    region_target_at(&targets, &[desktop], Point::new(270. - 300., 183. + 50.))
                        .unwrap();
                assert!(
                    card.contains(Point::new(260. - 300., 120. + 50.))
                        && card.contains(Point::new(260. - 300., 205. + 50.))
                );
                assert!(!card.contains(Point::new(480. - 300., 120. + 50.)));
                assert!(
                    targets.iter().any(|t| (t.bounds.min.y - 50.).abs() < 0.01
                        && t.bounds.height() <= 50.
                        && t.bounds.width() > 600.),
                    "whole toolbar"
                );
            }
        }
    }

    #[test]
    fn detects_text_only_editor_panes_and_a_status_bar() {
        let output = output(OutputTransform::Normal, 120, |x, y| {
            if !(44. ..452.).contains(&y) {
                return [50, 50, 50, 255];
            }
            let column = (12. ..144.).contains(&x)
                || (190. ..430.).contains(&x)
                || (500. ..620.).contains(&x);
            if column && (72. ..428.).contains(&y) && y as u32 % 24 < 12 && x as u32 % 8 < 5 {
                return [220, 220, 220, 255];
            }
            [15, 15, 15, 255]
        });
        let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(5);
        let grid = Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
        let regions = grid.regions(&budget, deadline);
        for (x, width) in [(0., 144.), (190., 240.), (500., 140.)] {
            assert!(
                regions.iter().any(|b| (b.min.x + 300. - x).abs() < 5.
                    && (b.width() - width).abs() < 8.
                    && b.height() > 330.
                    && b.height() < 410.),
                "missing pane at {x}: {regions:?}"
            );
        }
        assert!(
            regions
                .iter()
                .any(|b| b.width() > 630. && (b.min.y - 50. - 452.).abs() < 3. && b.height() < 32.),
            "status bar"
        );
    }

    #[test]
    fn whitespace_layout_is_bounded_and_preserves_indivisible_content() {
        let output = output(OutputTransform::Normal, 120, |x, y| {
            let mark = (20. ..270.).contains(&x) || (340. ..600.).contains(&x);
            if mark && ((40. ..170.).contains(&y) || (260. ..400.).contains(&y)) {
                [80, 80, 80, 255]
            } else {
                [15, 15, 15, 255]
            }
        });
        let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(5);
        let grid = Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
        let in_use = budget.in_use();
        let layouts = grid.layouts(&[], &budget, deadline);
        assert!(layouts.len() >= 4 && layouts.len() <= 192);
        assert!(layouts.iter().all(|b| b.w > 0
            && b.h > 0
            && b.x + b.w <= grid.image.width()
            && b.y + b.h <= grid.image.height()));
        // The same pixels could be one infographic with whitespace inside it.
        let image = BoxPixels {
            x: 0,
            y: 0,
            w: grid.image.width(),
            h: grid.image.height(),
        };
        assert!(grid.layouts(&[image], &budget, deadline).is_empty());
        assert!(grid.layouts(&[], &budget, Instant::now()).is_empty());
        assert!(
            grid.layouts(&[], &ImageMemoryBudget::new(1), deadline)
                .is_empty()
        );
        assert_eq!(budget.in_use(), in_use);
    }

    #[test]
    fn groups_captions_below_images_and_text_inside_a_different_background() {
        let output = output(OutputTransform::Normal, 120, |x, y| {
            if (40. ..130.).contains(&y)
                && ((20. ..180.).contains(&x) || (260. ..420.).contains(&x))
            {
                return if x as u32 % 12 < 6 {
                    [180, 40, 80, 255]
                } else {
                    [40, 140, 200, 255]
                };
            }
            let panel = (20. ..620.).contains(&x) && (240. ..430.).contains(&y);
            let caption = (146. ..185.).contains(&y)
                && ((20. ..170.).contains(&x) || (260. ..410.).contains(&x));
            let paragraph = panel && (40. ..590.).contains(&x) && (270. ..314.).contains(&y);
            if (caption || paragraph) && x as u32 % 8 < 5 && y as u32 % 16 < 10 {
                return [230, 230, 230, 255];
            }
            let v = if panel { 50 } else { 15 };
            [v, v, v, 255]
        });
        let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
        let deadline = Instant::now() + Duration::from_secs(5);
        let grid = Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
        let content = grid.content(&budget, deadline);
        assert_eq!(content.media.len(), 2);
        let caption_cards: Vec<_> = content
            .cards
            .iter()
            .map(|b| grid.to_global(*b))
            .filter(|r| r.height() > 125.)
            .collect();
        assert_eq!(caption_cards.len(), 2);
        assert!(caption_cards.iter().all(|r| r.width() < 190.));
        assert_eq!(
            content.sibling_groups.len(),
            1,
            "also retain the thumbnail strip"
        );
        assert!(content.text.iter().any(|b| {
            grid.to_global(*b)
                .contains(Point::new(200. - 300., 290. + 50.))
        }));
        assert_eq!(content.surfaces.len(), 1);
        let in_use = budget.in_use();
        assert!(
            grid.content(&budget, Instant::now())
                .boxes()
                .next()
                .is_none()
        );
        assert!(
            grid.content(&ImageMemoryBudget::new(1), deadline)
                .boxes()
                .next()
                .is_none()
        );
        assert_eq!(budget.in_use(), in_use, "temporary image buffers released");
    }

    #[test]
    fn finds_toolbar_sidebar_and_nested_content_at_fractional_scale_and_rotation() {
        for transform in [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ] {
            let output = output(transform, 180, panel_color);
            let result = detect(&output);
            for (x, y, w, h) in [
                (-300., 50., 640., 48.),
                (-300., 98., 160., 432.),
                (-140., 98., 480., 432.),
                (180., 98., 160., 432.),
            ] {
                let expected = Rect::<GlobalLogical>::from_xywh(x, y, w, h).unwrap();
                assert!(
                    result.iter().any(|r| (r.min.x - expected.min.x).abs() <= 2.
                        && (r.min.y - expected.min.y).abs() <= 2.
                        && (r.max.x - expected.max.x).abs() <= 2.
                        && (r.max.y - expected.max.y).abs() <= 2.),
                    "missing {expected:?} in {result:?} for {transform:?}"
                );
            }
        }
    }
    #[test]
    fn rejects_uniform_gradients_texture_and_text_fragments() {
        let uniform = output(OutputTransform::Normal, 120, |_, _| [40, 40, 40, 255]);
        assert!(detect(&uniform).is_empty());
        let gradient = output(OutputTransform::Normal, 120, |x, _| {
            let v = (x / 4.) as u8;
            [v, v, v, 255]
        });
        assert!(detect(&gradient).is_empty());
        let texture = output(OutputTransform::Normal, 120, |x, y| {
            let v = ((x as u32).wrapping_mul(73) ^ (y as u32).wrapping_mul(193)) as u8;
            [v, v.wrapping_mul(7), v.wrapping_mul(13), 255]
        });
        assert!(detect(&texture).is_empty());
        let text = output(OutputTransform::Normal, 120, |x, y| {
            let v = if (x as u32) % 12 < 5 && (y as u32) % 24 < 10 {
                210
            } else {
                40
            };
            [v, v, v, 255]
        });
        assert!(detect(&text).is_empty());
    }
    #[test]
    fn content_rejects_blank_gradients_and_unstructured_texture() {
        for kind in 0..3 {
            let output = output(OutputTransform::Normal, 120, |x, y| match kind {
                0 => [40, 40, 40, 255],
                1 => {
                    let v = (x / 4.) as u8;
                    [v, v, v, 255]
                }
                _ => {
                    let v = ((x as u32).wrapping_mul(73) ^ (y as u32).wrapping_mul(193)) as u8;
                    [v, v.wrapping_mul(7), v.wrapping_mul(13), 255]
                }
            });
            let budget = ImageMemoryBudget::new(8 * 1024 * 1024);
            let deadline = Instant::now() + Duration::from_secs(5);
            let grid =
                Grid::sample(&output, output.snapshot.logical_rect, &budget, deadline).unwrap();
            assert!(
                grid.content(&budget, deadline).boxes().next().is_none(),
                "kind={kind}"
            );
        }
    }

    #[test]
    fn bounds_scratch_memory_and_honors_deadline_and_crop() {
        let output = output(OutputTransform::Normal, 120, panel_color);
        let deadline = Instant::now() + Duration::from_secs(5);
        let tiny = ImageMemoryBudget::new(1);
        assert!(Grid::sample(&output, output.snapshot.logical_rect, &tiny, deadline).is_none());
        let budget = ImageMemoryBudget::new(2 * 1024 * 1024);
        assert!(
            Grid::sample(
                &output,
                output.snapshot.logical_rect,
                &budget,
                Instant::now()
            )
            .is_none()
        );
        let crop = Rect::from_xywh(-140., 98., 480., 432.).unwrap();
        let grid = Grid::sample(&output, crop, &budget, deadline).unwrap();
        assert!(grid.image.width() <= MAX_GRID_SIDE && grid.image.height() <= MAX_GRID_SIDE);
        assert!(grid.panels(Instant::now()).is_empty());
        let panels = grid.panels(deadline);
        assert_eq!(panels.len(), 2);
        assert!(panels.iter().all(|p| p.intersection(crop) == Some(*p)));
        assert!(budget.in_use() > 0);
        drop(grid);
        assert_eq!(budget.in_use(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn overlapping_windows_do_not_inherit_foreground_pixels_as_their_panels() {
        use crate::CapturePresentation;
        use crate::owner_wake::OwnerWake;
        use serde_json::json;
        use std::sync::mpsc;

        let output = output(OutputTransform::Normal, 120, panel_color);
        let capture = PreparedCapture {
            backend: cookie_cutter_wayland::CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: Duration::ZERO,
            presentations: vec![CapturePresentation {
                output_name: "test".into(),
                logical_rect: output.snapshot.logical_rect,
                document_rect: Some(output.snapshot.logical_rect),
            }],
            outputs: vec![output],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: None,
            memory_reservation: None,
        };
        let client = |width, floating| {
            json!({
                "at": [-300, 50], "size": [width, 480], "workspace": {"id": 1},
                "mapped": true, "hidden": false, "floating": floating, "pinned": false,
            })
        };
        let snapshot = Snapshot {
            monitors: serde_json::from_value(json!([{
                "name": "test", "x": -300, "y": 50, "width": 640, "height": 480,
                "scale": 1, "transform": 0, "activeWorkspace": {"id": 1},
                "specialWorkspace": {"id": 0},
            }]))
            .unwrap(),
            clients: serde_json::from_value(json!([client(640, false), client(320, true)]))
                .unwrap(),
        };
        let (sender, receiver) = mpsc::channel();
        let wake = OwnerWake::new().unwrap();
        let publisher = LookupPublisher {
            sender,
            wake: wake.notifier(),
        };
        let budget = ImageMemoryBudget::new(2 * 1024 * 1024);
        enrich(
            &snapshot.into(),
            &capture,
            &budget,
            &publisher,
            Instant::now() + Duration::from_secs(5),
            &LimitsConfig::default(),
        );
        let updates: Vec<_> = receiver.try_iter().collect();
        assert!(!updates.is_empty());
        assert!(
            updates
                .iter()
                .all(|update| matches!(update, LookupUpdate::Section { client: 1, .. }))
        );
        assert_eq!(budget.in_use(), 0);
    }
}
