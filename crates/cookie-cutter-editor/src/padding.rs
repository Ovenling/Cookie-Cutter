//! Non-interactive, non-exporting capture padding guides.
use cookie_cutter_core::{GlobalLogical, Rect as DocumentRect};
use cookie_cutter_editor_protocol::CanvasState;
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Vec2};

type Span = (f32, f32);
const TRANSITION_SECONDS: f64 = 0.22;

/// One padding size shared by every output; only the preview is interpolated.
#[derive(Default)]
pub struct Animation {
    from: f64,
    target: u32,
    started: f64,
}

impl Animation {
    pub fn update(&mut self, pixels: u32, now: f64) {
        if self.target == pixels {
            return;
        }
        self.from = self.sample(now);
        self.target = pixels;
        self.started = now;
    }

    pub fn sample(&self, now: f64) -> f64 {
        let target = f64::from(self.target);
        let t = ((now - self.started) / TRANSITION_SECONDS).clamp(0., 1.);
        if t >= 1. {
            return target;
        }
        let t = t * t * (3. - 2. * t);
        self.from + (target - self.from) * t
    }

    pub fn moving(&self, now: f64) -> bool {
        self.from != f64::from(self.target) && now < self.started + TRANSITION_SECONDS
    }

    pub fn regions(
        &self,
        scene: &CanvasState,
        captured_outputs: &[DocumentRect<GlobalLogical>],
        now: f64,
    ) -> Vec<DocumentRect<GlobalLogical>> {
        let pixels = self.sample(now);
        if pixels <= 0. {
            return Vec::new();
        }
        captured_outputs
            .iter()
            .flat_map(|output| {
                scene.undimmed_regions.iter().filter_map(move |region| {
                    cookie_cutter_core::export::expanded_capture_region(
                        *region,
                        pixels,
                        scene.export_scale_120,
                    )
                    .ok()?
                    .intersection(*output)
                })
            })
            .collect()
    }
}

struct Band {
    top: f32,
    bottom: f32,
    padded: Vec<Span>,
    original: Vec<Span>,
}

fn spans(rects: &[Rect], top: f32, bottom: f32) -> Vec<Span> {
    let mut spans: Vec<_> = rects
        .iter()
        .filter(|rect| rect.top() < bottom && rect.bottom() > top)
        .map(|rect| (rect.left(), rect.right()))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<Span> = Vec::new();
    for (left, right) in spans {
        if let Some(last) = merged.last_mut()
            && left <= last.1
        {
            last.1 = last.1.max(right);
        } else {
            merged.push((left, right));
        }
    }
    merged
}

fn subtract(source: &[Span], excluded: &[Span]) -> Vec<Span> {
    let mut result = Vec::new();
    for &(left, right) in source {
        let mut cursor = left;
        for &(start, end) in excluded {
            if end <= cursor {
                continue;
            }
            if start >= right {
                break;
            }
            if start > cursor {
                result.push((cursor, start));
            }
            cursor = cursor.max(end);
            if cursor >= right {
                break;
            }
        }
        if cursor < right {
            result.push((cursor, right));
        }
    }
    result
}

/// Sweep both unions together, so intersecting margins receive tint only once
/// and no padding tint covers the interior of another original region.
pub(crate) fn geometry(padded: &[Rect], original: &[Rect]) -> (Vec<Rect>, Vec<[Pos2; 2]>) {
    let mut ys: Vec<_> = padded
        .iter()
        .chain(original)
        .flat_map(|rect| [rect.top(), rect.bottom()])
        .collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    let bands: Vec<_> = ys
        .windows(2)
        .map(|y| Band {
            top: y[0],
            bottom: y[1],
            padded: spans(padded, y[0], y[1]),
            original: spans(original, y[0], y[1]),
        })
        .collect();
    let mut fill = Vec::new();
    let mut edges = Vec::new();
    let mut previous: &[Span] = &[];
    for band in &bands {
        for (left, right) in subtract(&band.padded, &band.original) {
            fill.push(Rect::from_min_max(
                Pos2::new(left, band.top),
                Pos2::new(right, band.bottom),
            ));
        }
        for (left, right) in subtract(&band.padded, previous)
            .into_iter()
            .chain(subtract(previous, &band.padded))
        {
            edges.push([Pos2::new(left, band.top), Pos2::new(right, band.top)]);
        }
        for &(left, right) in &band.padded {
            edges.push([Pos2::new(left, band.top), Pos2::new(left, band.bottom)]);
            edges.push([Pos2::new(right, band.top), Pos2::new(right, band.bottom)]);
        }
        previous = &band.padded;
    }
    if let Some(last) = bands.last() {
        for &(left, right) in previous {
            edges.push([Pos2::new(left, last.bottom), Pos2::new(right, last.bottom)]);
        }
    }
    // Join adjacent collinear edges to keep a static dash rhythm through the
    // sweep's internal partitions and across neighboring monitor boundaries.
    edges.sort_by(|a, b| {
        let key = |line: &[Pos2; 2]| {
            if line[0].y == line[1].y {
                (0, line[0].y, line[0].x)
            } else {
                (1, line[0].x, line[0].y)
            }
        };
        let a = key(a);
        let b = key(b);
        a.0.cmp(&b.0)
            .then(a.1.total_cmp(&b.1))
            .then(a.2.total_cmp(&b.2))
    });
    let mut joined: Vec<[Pos2; 2]> = Vec::new();
    for edge in edges {
        if let Some(last) = joined.last_mut()
            && last[1] == edge[0]
            && ((last[0].y == last[1].y && edge[0].y == edge[1].y)
                || (last[0].x == last[1].x && edge[0].x == edge[1].x))
        {
            last[1] = edge[1];
        } else {
            joined.push(edge);
        }
    }
    (fill, joined)
}

fn dashed(painter: &Painter, [from, to]: [Pos2; 2], color: Color32) {
    if color.a() == 0 {
        return;
    }
    let length = from.distance(to);
    if length <= 0. {
        return;
    }
    let clip = painter.clip_rect().expand(2.);
    if !Rect::from_two_pos(from, to).expand(2.).intersects(clip) {
        return;
    }
    let (start, end) = if from.x == to.x {
        (
            (clip.top() - from.y).max(0.),
            (clip.bottom() - from.y).min(length),
        )
    } else {
        (
            (clip.left() - from.x).max(0.),
            (clip.right() - from.x).min(length),
        )
    };
    let direction = (to - from) / length;
    let mut offset = (start / 10.).floor() * 10.;
    while offset < end {
        let line = [
            from + direction * offset,
            from + direction * (offset + 6.).min(length),
        ];
        painter.line_segment(
            line,
            (
                3.,
                Color32::from_black_alpha((150_u16 * u16::from(color.a()) / 255) as u8),
            ),
        );
        painter.line_segment(line, (1.5, color));
        offset += 10.;
    }
}

pub fn paint(
    painter: &Painter,
    scene: &CanvasState,
    padded_regions: &[DocumentRect<GlobalLogical>],
    document: DocumentRect<GlobalLogical>,
    target: Rect,
    editor: &cookie_cutter_core::config::EditorConfig,
) {
    if padded_regions.is_empty() {
        return;
    }
    let mapped = |rect| crate::content::mapped_rect(rect, document, target);
    let padded: Vec<_> = padded_regions.iter().copied().map(mapped).collect();
    let original: Vec<_> = scene.undimmed_regions.iter().copied().map(mapped).collect();
    let (fill, edges) = geometry(&padded, &original);
    if !fill.iter().any(|rect| rect.intersect(target).is_positive()) {
        return;
    }
    let outline = crate::content::outline_color(&editor.padding_outline_color);
    let background = crate::content::outline_color(&editor.padding_background_color);
    for rect in fill {
        painter.rect_filled(rect, 0., background);
    }
    for edge in edges {
        dashed(painter, edge, outline);
    }
    if scene.notice.is_none() {
        legend(painter, target, outline, background);
    }
}

fn legend(painter: &Painter, target: Rect, outline: Color32, background: Color32) {
    let font = FontId::proportional(13.);
    let region = painter.layout_no_wrap("Region".into(), font.clone(), Color32::from_gray(225));
    let padding = painter.layout_no_wrap(
        "Padding included in output".into(),
        font,
        Color32::from_gray(225),
    );
    let width = 12. + 38. + 8. + region.size().x + 24. + 38. + 8. + padding.size().x + 12.;
    if target.width() < width + 24. || target.height() < 120. {
        return;
    }
    let rect = Rect::from_center_size(
        Pos2::new(target.center().x, target.bottom() - 30.),
        Vec2::new(width, 36.),
    );
    painter.rect_filled(rect, 6., Color32::from_rgba_unmultiplied(24, 27, 30, 235));
    painter.rect_stroke(
        rect,
        6.,
        (1., Color32::from_gray(75)),
        egui::StrokeKind::Inside,
    );
    let y = rect.center().y;
    let x = rect.left() + 12.;
    let colors = [
        cookie_cutter_core::config::HexColor("#ffffff".into()),
        cookie_cutter_core::config::HexColor("#000000".into()),
    ];
    crate::outline::selection_outline(
        painter,
        vec![Pos2::new(x, y), Pos2::new(x + 38., y)],
        &colors,
        0.,
        0.,
    );
    painter.galley(
        Pos2::new(x + 46., y - region.size().y / 2.),
        region.clone(),
        Color32::WHITE,
    );
    let divider = x + 46. + region.size().x + 12.;
    painter.line_segment(
        [Pos2::new(divider, y - 8.), Pos2::new(divider, y + 8.)],
        (1., Color32::from_gray(75)),
    );
    let x = divider + 12.;
    painter.rect_filled(
        Rect::from_min_max(Pos2::new(x, y - 6.), Pos2::new(x + 38., y + 6.)),
        0.,
        background,
    );
    dashed(painter, [Pos2::new(x, y), Pos2::new(x + 38., y)], outline);
    painter.galley(
        Pos2::new(x + 46., y - padding.size().y / 2.),
        padding,
        Color32::WHITE,
    );
}

pub fn region_badge(
    painter: &Painter,
    scene: &CanvasState,
    document: DocumentRect<GlobalLogical>,
    target: Rect,
) {
    let Some(region) = scene
        .regions
        .iter()
        .find(|region| scene.selected_regions.last() == Some(&region.id))
    else {
        return;
    };
    let rect = crate::content::mapped_rect(region.rect, document, target);
    let scale = f64::from(scene.export_scale_120) / 120.;
    let text = format!(
        "Region · {:.0} × {:.0}",
        region.rect.width() * scale,
        region.rect.height() * scale
    );
    let galley = painter.layout_no_wrap(text, FontId::proportional(13.), Color32::from_gray(235));
    let size = galley.size() + Vec2::new(16., 10.);
    if rect.width() < size.x + 16. || rect.height() < size.y + 16. {
        return;
    }
    let min = Pos2::new(
        rect.left().max(target.left()) + 8.,
        rect.top().max(target.top()) + 8.,
    );
    let badge = Rect::from_min_size(min, size);
    if !target.contains_rect(badge) || !rect.contains_rect(badge) {
        return;
    }
    painter.rect_filled(badge, 4., Color32::from_rgba_unmultiplied(24, 27, 30, 235));
    painter.text(
        badge.center(),
        Align2::CENTER_CENTER,
        galley.text(),
        FontId::proportional(13.),
        Color32::from_gray(235),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(regions: Vec<DocumentRect<GlobalLogical>>) -> CanvasState {
        CanvasState {
            dim_amount: 0.4,
            notice: Some("test".into()),
            regions: vec![],
            undimmed_regions: regions,
            padded_regions: vec![],
            export_scale_120: 120,
            objects: vec![],
            selected_regions: vec![],
            selected_objects: vec![],
            rotating_objects: false,
            editing_object: None,
            object_marquee: None,
        }
    }

    #[test]
    fn padding_size_grows_smoothly_and_finishes_at_the_selected_value() {
        let mut animation = Animation::default();
        animation.update(64, 1.);
        assert_eq!(animation.sample(1.), 0.);
        assert!(animation.moving(1.));
        assert!((animation.sample(1.055) - 10.).abs() < 1e-9);
        assert!((animation.sample(1.11) - 32.).abs() < 1e-9);
        assert_eq!(animation.sample(1.3), 64.);
        assert!(!animation.moving(1.3));
    }

    #[test]
    fn configured_padding_colors_reach_the_native_guides() {
        let document = DocumentRect::from_xywh(0., 0., 200., 200.).unwrap();
        let target = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.));
        let scene = scene(vec![DocumentRect::from_xywh(50., 50., 100., 100.).unwrap()]);
        let padded = [DocumentRect::from_xywh(30., 30., 140., 140.).unwrap()];
        let editor = cookie_cutter_core::config::EditorConfig {
            padding_outline_color: cookie_cutter_core::config::HexColor("#ff000080".into()),
            padding_background_color: cookie_cutter_core::config::HexColor("#00ff0040".into()),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(target),
                ..Default::default()
            },
            |ctx| {
                crate::content::chrome(
                    &ctx.layer_painter(egui::LayerId::background()),
                    &editor,
                    crate::content::Preview {
                        scene: &scene,
                        padded_regions: &padded,
                    },
                    &[],
                    document,
                    target,
                    0.,
                );
            },
        );
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == Color32::from_rgba_unmultiplied(0,255,0,64))));
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::LineSegment {stroke,..} if stroke.color == Color32::from_rgba_unmultiplied(255,0,0,128))));
    }

    #[test]
    fn dragging_retargets_from_the_visible_size_and_zero_shrinks_smoothly() {
        let mut animation = Animation::default();
        animation.update(64, 1.);
        let midway = animation.sample(1.11);
        animation.update(48, 1.11);
        assert_eq!(animation.sample(1.11), midway);
        let next = animation.sample(1.22);
        assert!((next - 40.).abs() < 1e-9);
        animation.update(48, 1.22);
        assert_eq!(animation.sample(1.22), next);
        assert_eq!(animation.sample(1.4), 48.);
        animation.update(0, 1.4);
        assert_eq!(animation.sample(1.4), 48.);
        assert!((animation.sample(1.51) - 24.).abs() < 1e-9);
        assert_eq!(animation.sample(1.7), 0.);
        assert!(!animation.moving(1.7));
    }

    #[test]
    fn animated_geometry_matches_export_with_mixed_scales_clipping_and_monitor_gaps() {
        use cookie_cutter_core::{ColorDescription, OutputSnapshot, OutputTransform};
        let bounds = [
            DocumentRect::from_xywh(-40., 0., 40., 100.).unwrap(),
            DocumentRect::from_xywh(20., 0., 40., 100.).unwrap(),
        ];
        let outputs = [
            OutputSnapshot::new(
                "left",
                bounds[0],
                40,
                100,
                OutputTransform::Normal,
                120,
                ColorDescription::Srgb,
            )
            .unwrap(),
            OutputSnapshot::new(
                "right",
                bounds[1],
                80,
                200,
                OutputTransform::Normal,
                240,
                ColorDescription::Srgb,
            )
            .unwrap(),
        ];
        let mut scene = scene(vec![
            DocumentRect::from_xywh(-20., 30., 15., 10.).unwrap(),
            DocumentRect::from_xywh(25., 30., 20., 10.).unwrap(),
        ]);
        let exported = cookie_cutter_core::export::capture_region_geometry(
            &scene.undimmed_regions,
            &outputs,
            64,
        )
        .unwrap();
        scene.export_scale_120 = exported.export_scale_120;
        scene.padded_regions = exported.clipped_regions_gls.clone();
        let mut animation = Animation::default();
        animation.update(64, 0.);
        assert!(animation.regions(&scene, &bounds, 0.).is_empty());
        assert_eq!(
            animation.regions(&scene, &bounds, 0.055),
            [
                DocumentRect::from_xywh(-25., 25., 25., 20.).unwrap(),
                DocumentRect::from_xywh(20., 25., 30., 20.).unwrap(),
            ]
        );
        for step in 1..=22 {
            for region in animation.regions(&scene, &bounds, f64::from(step) / 100.) {
                assert!(region.max.x <= 0. || region.min.x >= 20.);
                assert!(
                    bounds
                        .iter()
                        .any(|output| region.intersection(*output) == Some(region))
                );
            }
        }
        assert_eq!(
            animation.regions(&scene, &bounds, 0.22),
            exported.clipped_regions_gls
        );
        assert_eq!(scene.padded_regions, exported.clipped_regions_gls);
        animation.update(0, 1.);
        assert!(!animation.regions(&scene, &bounds, 1.11).is_empty());
        assert!(animation.regions(&scene, &bounds, 1.3).is_empty());
    }

    #[cfg(not(windows))]
    #[test]
    fn animated_source_reveal_and_painted_guides_share_the_same_boundary() {
        let document = DocumentRect::from_xywh(0., 0., 320., 320.).unwrap();
        let scene = scene(vec![
            DocumentRect::from_xywh(100., 100., 100., 100.).unwrap(),
        ]);
        let target = rect(0., 0., 320., 320.);
        let mut animation = Animation::default();
        animation.update(64, 0.);
        let padded = animation.regions(&scene, &[document], 0.11);
        let shapes = crate::content::Content::new(cookie_cutter_core::ImageMemoryBudget::new(0))
            .shapes(
                egui::TextureId::Managed(0),
                &[],
                document,
                target,
                target,
                Some(crate::content::Preview {
                    scene: &scene,
                    padded_regions: &padded,
                }),
            );
        assert_eq!(shapes[2].clip_rect, rect(68., 68., 164., 164.));
        let ctx = egui::Context::default();
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(target),
                ..Default::default()
            },
            |ctx| {
                paint(
                    &ctx.layer_painter(egui::LayerId::background()),
                    &scene,
                    &padded,
                    document,
                    target,
                    &cookie_cutter_core::config::EditorConfig::default(),
                );
            },
        );
        let mut tinted_margin = 0;
        for shape in output.shapes {
            match shape.shape {
                egui::Shape::Rect(shape) => {
                    assert!(
                        !shape.rect.contains(Pos2::new(150., 150.)),
                        "original region was tinted"
                    );
                    tinted_margin += usize::from(shape.rect.contains(Pos2::new(80., 150.)));
                }
                egui::Shape::LineSegment { points, .. } => {
                    assert!(points.iter().all(|point| (68.0..=232.0).contains(&point.x)
                        && (68.0..=232.0).contains(&point.y)));
                }
                other => panic!("unexpected padding shape: {other:?}"),
            }
        }
        assert_eq!(tinted_margin, 1);
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
    }
    #[test]
    fn overlapping_padding_is_tinted_once_and_excludes_all_region_interiors() {
        let original = [rect(20., 20., 20., 20.), rect(45., 20., 20., 20.)];
        let (fill, edges) = geometry(
            &[rect(10., 10., 40., 40.), rect(35., 10., 40., 40.)],
            &original,
        );
        for (point, expected) in [
            (Pos2::new(42., 30.), 1),
            (Pos2::new(36., 30.), 0),
            (Pos2::new(48., 30.), 0),
            (Pos2::new(37., 15.), 1),
            (Pos2::new(5., 5.), 0),
        ] {
            assert_eq!(
                fill.iter().filter(|rect| rect.contains(point)).count(),
                expected
            );
        }
        assert_eq!(edges.len(), 4);
        assert!(
            !edges
                .iter()
                .any(|edge| edge[0].x == 35. || edge[0].x == 50.)
        );
    }
    #[test]
    fn touching_output_slices_have_no_internal_padding_border() {
        let (_, edges) = geometry(&[rect(-20., 0., 20., 40.), rect(0., 0., 20., 40.)], &[]);
        assert_eq!(edges.len(), 4);
        assert!(!edges.iter().any(|edge| edge[0].x == 0. && edge[1].x == 0.));
    }
    #[test]
    fn nested_regions_and_zero_actual_padding_have_no_tint() {
        let outer = rect(0., 0., 100., 100.);
        let inner = rect(20., 20., 10., 10.);
        assert!(geometry(&[outer, inner], &[outer, inner]).0.is_empty());
    }
}
