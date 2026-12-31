//! Non-exported Region hover feedback using the same frozen targets as the owner.
use cookie_cutter_core::config::TargetTransitionEasing;
use cookie_cutter_core::{CaptureRegion, GlobalLogical, Point, Rect, RegionId, ToolKind};
use cookie_cutter_editor_protocol::{
    RegionTarget, region_extension, region_target_at_with_sections,
};
use egui::{Color32, Context, Pos2, Stroke, StrokeKind};

const TRANSITION_SECONDS: f64 = 0.22;

/// One animation shared by all outputs, in global logical coordinates.
#[derive(Debug)]
pub struct Animation {
    duration_seconds: f64,
    easing: TargetTransitionEasing,
    from: Option<Rect<GlobalLogical>>,
    target: Option<Rect<GlobalLogical>>,
    started: f64,
}
impl Default for Animation {
    fn default() -> Self {
        Self {
            duration_seconds: TRANSITION_SECONDS,
            easing: TargetTransitionEasing::default(),
            from: None,
            target: None,
            started: 0.,
        }
    }
}
impl Animation {
    pub fn set_duration_ms(&mut self, ms: u32) {
        self.duration_seconds = f64::from(ms) / 1000.;
    }
    pub fn set_easing(&mut self, easing: TargetTransitionEasing) {
        self.easing = easing;
    }
    pub fn destination(&self) -> Option<Rect<GlobalLogical>> {
        self.target
    }
    pub fn update(&mut self, target: Option<Rect<GlobalLogical>>, now: f64) {
        if self.target == target {
            return;
        }
        // Retarget from the currently displayed rectangle, including mid-flight.
        // A newly visible outline starts directly at its destination.
        self.from = self.sample(now).or(target);
        self.target = target;
        self.started = now;
    }
    pub fn sample(&self, now: f64) -> Option<Rect<GlobalLogical>> {
        let target = self.target?;
        let from = self.from.unwrap_or(target);
        if self.duration_seconds == 0. {
            return Some(target);
        }
        let t = ((now - self.started) / self.duration_seconds).clamp(0., 1.);
        if t >= 1. || from == target {
            return Some(target);
        }
        let t = match self.easing {
            TargetTransitionEasing::Smoothstep => t * t * (3. - 2. * t),
            TargetTransitionEasing::Linear => t,
            TargetTransitionEasing::EaseIn => t * t * t,
            TargetTransitionEasing::EaseOut => 1. - (1. - t).powi(3),
            TargetTransitionEasing::EaseInOut if t < 0.5 => 4. * t * t * t,
            TargetTransitionEasing::EaseInOut => 1. - (-2. * t + 2.).powi(3) / 2.,
        };
        let point = |a: Point<GlobalLogical>, b: Point<GlobalLogical>| {
            Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
        };
        Some(Rect {
            min: point(from.min, target.min),
            max: point(from.max, target.max),
        })
    }
    pub fn moving(&self, now: f64) -> bool {
        self.target.is_some()
            && self.from != self.target
            && now < self.started + self.duration_seconds
    }
}

#[allow(clippy::too_many_arguments)]
pub fn target(
    ctx: &Context,
    tool: ToolKind,
    targets: &[RegionTarget],
    regions: &[CaptureRegion],
    selected: &[RegionId],
    document: Rect<GlobalLogical>,
    canvas: egui::Rect,
    dialog: bool,
) -> Option<Rect<GlobalLogical>> {
    if tool != ToolKind::Region || dialog || ctx.input(|i| i.pointer.any_down()) {
        return None;
    }
    let pos = ctx.pointer_hover_pos()?;
    if !canvas.contains(pos) || !crate::brush_cursor::on_canvas(ctx, pos) {
        return None;
    }
    let scale = f64::from(canvas.width()) / document.width();
    let point = Point::new(
        document.min.x + f64::from(pos.x - canvas.min.x) / scale,
        document.min.y + f64::from(pos.y - canvas.min.y) / scale,
    );
    if regions.iter().any(|region| region.rect.contains(point)) {
        return None;
    }
    let bounds = region_target_at_with_sections(
        targets,
        &[document],
        point,
        !ctx.input(|i| i.modifiers.alt),
    )?;
    let extension = ctx
        .input(|i| i.modifiers.shift)
        .then(|| region_extension(regions, selected, bounds))
        .flatten();
    if let Some((id, extended)) = extension {
        ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        return regions
            .iter()
            .find(|r| r.id == id)
            .filter(|r| r.rect != extended)
            .map(|_| extended);
    }
    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
    (!regions.iter().any(|region| region.rect == bounds)).then_some(bounds)
}

pub fn paint_bounds(
    ctx: &Context,
    color: &cookie_cutter_core::config::HexColor,
    bounds: Rect<GlobalLogical>,
    document: Rect<GlobalLogical>,
    canvas: egui::Rect,
) {
    let scale = f64::from(canvas.width()) / document.width();
    let map = |p: Point<GlobalLogical>| {
        Pos2::new(
            canvas.min.x + ((p.x - document.min.x) * scale) as f32,
            canvas.min.y + ((p.y - document.min.y) * scale) as f32,
        )
    };
    let rect = egui::Rect::from_min_max(map(bounds.min), map(bounds.max));
    if !rect.intersect(canvas).is_positive() {
        return;
    }
    let painter = ctx
        .layer_painter(egui::LayerId::background())
        .with_clip_rect(canvas);
    // Keep candidate feedback solid; marching dashes identify selected regions.
    painter.rect_stroke(
        rect,
        0.,
        Stroke::new(4.0_f32, Color32::from_rgb(48, 33, 12)),
        StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.shrink(1.),
        0.,
        Stroke::new(2.0_f32, crate::content::outline_color(color)),
        StrokeKind::Inside,
    );
    crate::test_geometry::record(ctx, "Region hover", rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timing_curves_keep_endpoints_bounds_and_continuous_retargeting() {
        let a = Rect::from_xywh(-100., 20., 80., 100.).unwrap();
        let b = Rect::from_xywh(300., -60., 240., 40.).unwrap();
        for (easing, quarter) in [
            (TargetTransitionEasing::Smoothstep, 0.15625),
            (TargetTransitionEasing::Linear, 0.25),
            (TargetTransitionEasing::EaseIn, 0.015625),
            (TargetTransitionEasing::EaseOut, 0.578125),
            (TargetTransitionEasing::EaseInOut, 0.0625),
        ] {
            let mut animation = Animation::default();
            animation.set_duration_ms(1000);
            animation.set_easing(easing);
            animation.update(Some(a), 0.);
            assert_eq!(animation.sample(0.), Some(a));
            animation.update(Some(b), 1.);
            assert_eq!(animation.sample(1.), Some(a));
            assert!(
                (animation.sample(1.25).unwrap().min.x - (-100. + 400. * quarter)).abs() < 1e-9
            );
            let mut previous = a.min.x;
            for step in 0..=100 {
                let bounds = animation.sample(1. + f64::from(step) / 100.).unwrap();
                assert!(bounds.min.x >= previous && bounds.min.x <= b.min.x);
                assert!((a.width()..=b.width()).contains(&bounds.width()));
                assert!((b.height()..=a.height()).contains(&bounds.height()));
                previous = bounds.min.x;
            }
            assert_eq!(animation.sample(2.), Some(b));
            let midway = animation.sample(1.4);
            animation.update(Some(a), 1.4);
            assert_eq!(animation.sample(1.4), midway);
            animation.set_duration_ms(0);
            animation.update(Some(b), 1.5);
            assert_eq!(animation.sample(1.5), Some(b));
            assert!(!animation.moving(1.5));
            animation.update(None, 2.);
            assert_eq!(animation.sample(2.), None);
            animation.update(Some(a), 3.);
            assert_eq!(animation.sample(3.), Some(a));
        }
    }

    #[test]
    fn configurable_duration_can_slow_or_disable_transitions() {
        let a = Rect::from_xywh(0., 0., 100., 100.).unwrap();
        let b = Rect::from_xywh(200., 0., 100., 100.).unwrap();
        let mut animation = Animation::default();
        animation.set_duration_ms(1000);
        animation.set_easing(TargetTransitionEasing::Linear);
        animation.update(Some(a), 0.);
        animation.update(Some(b), 1.);
        assert!(animation.moving(1.5));
        assert_eq!(animation.sample(1.5).unwrap().min.x, 100.);
        assert_eq!(animation.sample(2.), Some(b));
        animation.set_duration_ms(0);
        animation.update(Some(a), 3.);
        assert_eq!(animation.sample(3.), Some(a));
        assert!(!animation.moving(3.));
    }
    #[test]
    fn first_appearance_is_immediate_and_retargeting_is_continuous() {
        let a = Rect::from_xywh(-800., 20., 400., 300.).unwrap();
        let b = Rect::from_xywh(100., 40., 700., 500.).unwrap();
        let c = Rect::from_xywh(900., -100., 200., 400.).unwrap();
        let mut animation = Animation::default();
        animation.update(Some(a), 0.);
        assert_eq!(animation.sample(0.), Some(a));
        assert!(!animation.moving(0.));
        animation.update(Some(b), 1.);
        assert_eq!(animation.sample(1.), Some(a));
        assert!(animation.moving(1.));
        let midway = animation.sample(1. + TRANSITION_SECONDS / 2.).unwrap();
        assert!(midway.min.x > a.min.x && midway.min.x < b.min.x);
        assert!(midway.width() > a.width() && midway.width() < b.width());
        animation.update(Some(c), 1. + TRANSITION_SECONDS / 2.);
        assert_eq!(animation.sample(1. + TRANSITION_SECONDS / 2.), Some(midway));
        assert_eq!(animation.sample(2.), Some(c));
        assert!(!animation.moving(2.));
        animation.update(None, 2.);
        assert_eq!(animation.sample(2.), None);
        animation.update(Some(b), 2.1);
        assert_eq!(animation.sample(2.1), Some(b));
        assert!(!animation.moving(2.1));
    }

    #[test]
    fn repeated_hover_does_not_restart_animation() {
        let a = Rect::from_xywh(0., 0., 100., 100.).unwrap();
        let b = Rect::from_xywh(500., 400., 200., 200.).unwrap();
        let mut animation = Animation::default();
        animation.update(Some(a), 0.);
        animation.update(Some(b), 1.);
        animation.update(Some(b), 1.1);
        assert!(animation.moving(1.2));
        let finished = 1. + TRANSITION_SECONDS + 0.01;
        assert_eq!(animation.sample(finished), Some(b));
        assert!(!animation.moving(finished));
    }

    #[test]
    fn candidate_outline_is_solid_amber_with_a_dark_outline() {
        let ctx = crate::ui_fonts::context();
        let document = Rect::from_xywh(0., 0., 400., 300.).unwrap();
        let canvas = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(400., 300.));
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            paint_bounds(
                ctx,
                &cookie_cutter_core::config::EditorConfig::default().target_highlight_color,
                document,
                document,
                canvas,
            );
        });
        let outlines: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Rect(rect) = &shape.shape {
                    Some((rect.rect, rect.stroke))
                } else {
                    assert!(!matches!(
                        shape.shape,
                        egui::Shape::LineSegment { .. } | egui::Shape::Path(_)
                    ));
                    None
                }
            })
            .collect();
        assert_eq!(
            outlines,
            [
                (canvas, Stroke::new(4.0_f32, Color32::from_rgb(48, 33, 12))),
                (
                    canvas.shrink(1.),
                    Stroke::new(2.0_f32, Color32::from_rgb(255, 191, 71))
                ),
            ]
        );
    }

    #[test]
    fn cursor_inside_existing_region_hides_candidate_and_leaving_restores_it() {
        let document = Rect::from_xywh(-800., -100., 800., 600.).unwrap();
        let canvas = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(400., 300.));
        // Compare complete global bounds, including a window spanning outputs.
        let window = Rect::from_xywh(-600.5, -50.25, 900., 200.).unwrap();
        for candidate in [window, document] {
            let ctx = crate::ui_fonts::context();
            let targets = if candidate == window {
                vec![RegionTarget {
                    sibling_group: None,
                    section: false,
                    bounds: window,
                    hit_bounds: window,
                }]
            } else {
                vec![]
            };
            let mut animation = Animation::default();
            let shifted = Rect::from_xywh(
                candidate.min.x + 0.01,
                candidate.min.y,
                candidate.width(),
                candidate.height(),
            )
            .unwrap();
            let resized = Rect::from_xywh(
                candidate.min.x,
                candidate.min.y,
                candidate.width() + 0.01,
                candidate.height(),
            )
            .unwrap();
            for (index, (existing, expected)) in [
                (None, Some(candidate)),
                (Some(candidate), None),
                (None, Some(candidate)),
                (Some(shifted), None),
                (Some(resized), None),
                (Some(Rect::from_xywh(-510., -10., 20., 20.).unwrap()), None),
                (
                    Some(Rect::from_xywh(-790., -90., 20., 20.).unwrap()),
                    Some(candidate),
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let regions: Vec<_> = existing
                    .map(|rect| CaptureRegion::new(rect).unwrap())
                    .into_iter()
                    .collect();
                let _ = ctx.run(
                    egui::RawInput {
                        modifiers: egui::Modifiers {
                            shift: index == 5,
                            alt: index == 4,
                            ..Default::default()
                        },
                        events: vec![egui::Event::PointerMoved(Pos2::new(150., 50.))],
                        ..Default::default()
                    },
                    |ctx| {
                        let selected: Vec<_> = regions.iter().map(|region| region.id).collect();
                        let hover = target(
                            ctx,
                            ToolKind::Region,
                            &targets,
                            &regions,
                            &selected,
                            document,
                            canvas,
                            false,
                        );
                        assert_eq!(hover, expected);
                        animation.update(hover, index as f64);
                        assert_eq!(animation.sample(index as f64), expected);
                        assert!(!animation.moving(index as f64));
                    },
                );
            }
        }
    }

    #[test]
    fn shift_hover_shows_the_last_selected_regions_union_and_alt_bypasses_sections() {
        let ctx = crate::ui_fonts::context();
        let document = Rect::from_xywh(-200., 0., 800., 600.).unwrap();
        let canvas = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));
        let region = CaptureRegion::new(Rect::from_xywh(-180., 20., 40., 40.).unwrap()).unwrap();
        let section = Rect::from_xywh(0., 100., 100., 60.).unwrap();
        let window = Rect::from_xywh(-20., 80., 200., 120.).unwrap();
        let targets = [
            RegionTarget {
                bounds: section,
                hit_bounds: section,
                section: true,
                sibling_group: None,
            },
            RegionTarget {
                bounds: window,
                hit_bounds: window,
                section: false,
                sibling_group: None,
            },
        ];
        for (shift, alt, selected) in [
            (false, false, true),
            (true, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let expected_target = if alt { window } else { section };
            let expected = if shift && selected {
                region_extension(std::slice::from_ref(&region), &[region.id], expected_target)
                    .unwrap()
                    .1
            } else {
                expected_target
            };
            let _ = ctx.run(
                egui::RawInput {
                    modifiers: egui::Modifiers {
                        shift,
                        alt,
                        ..Default::default()
                    },
                    events: vec![egui::Event::PointerMoved(Pos2::new(250., 120.))],
                    ..Default::default()
                },
                |ctx| {
                    let selected_ids = if selected { vec![region.id] } else { vec![] };
                    assert_eq!(
                        target(
                            ctx,
                            ToolKind::Region,
                            &targets,
                            std::slice::from_ref(&region),
                            &selected_ids,
                            document,
                            canvas,
                            false
                        ),
                        Some(expected)
                    );
                },
            );
        }
    }

    #[test]
    fn alt_hover_uses_the_same_whole_window_target_as_click() {
        let document = Rect::from_xywh(0., 0., 800., 600.).unwrap();
        let window = Rect::from_xywh(20., 20., 500., 400.).unwrap();
        let section = Rect::from_xywh(20., 20., 100., 400.).unwrap();
        let targets = [
            RegionTarget {
                sibling_group: None,
                section: true,
                bounds: section,
                hit_bounds: section,
            },
            RegionTarget {
                sibling_group: None,
                section: false,
                bounds: window,
                hit_bounds: window,
            },
        ];
        let canvas = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));
        for alt in [false, true] {
            let ctx = crate::ui_fonts::context();
            let _ = ctx.run(
                egui::RawInput {
                    modifiers: egui::Modifiers {
                        alt,
                        ..Default::default()
                    },
                    events: vec![egui::Event::PointerMoved(Pos2::new(50., 50.))],
                    ..Default::default()
                },
                |ctx| {
                    assert_eq!(
                        target(
                            ctx,
                            ToolKind::Region,
                            &targets,
                            &[],
                            &[],
                            document,
                            canvas,
                            false
                        ),
                        Some(if alt { window } else { section })
                    );
                },
            );
        }
    }
    #[test]
    fn hover_maps_negative_coordinates_and_stays_out_of_other_tools_and_drags() {
        let ctx = crate::ui_fonts::context();
        let document = Rect::from_xywh(-800., -100., 800., 600.).unwrap();
        let bounds = Rect::from_xywh(-600., 0., 300., 200.).unwrap();
        let targets = [RegionTarget {
            sibling_group: None,
            section: false,
            bounds,
            hit_bounds: bounds,
        }];
        let canvas = egui::Rect::from_min_size(Pos2::new(20., 30.), egui::vec2(400., 300.));
        for (tool, dialog, down, pos, expected) in [
            (
                ToolKind::Region,
                false,
                false,
                Pos2::new(140., 100.),
                Some([120., 80., 270., 180.]),
            ),
            (
                ToolKind::Region,
                false,
                false,
                Pos2::new(30., 40.),
                Some([20., 30., 420., 330.]),
            ),
            (ToolKind::Region, true, false, Pos2::new(140., 100.), None),
            (ToolKind::Pointer, false, false, Pos2::new(140., 100.), None),
            (ToolKind::Region, false, true, Pos2::new(140., 100.), None),
        ] {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: down,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    if let Some(bounds) =
                        target(ctx, tool, &targets, &[], &[], document, canvas, dialog)
                    {
                        paint_bounds(
                            ctx,
                            &cookie_cutter_core::config::EditorConfig::default()
                                .target_highlight_color,
                            bounds,
                            document,
                            canvas,
                        );
                    }
                },
            );
            let geometry = ctx.data_mut(|d| {
                d.get_temp::<std::collections::BTreeMap<String, [f32; 4]>>(egui::Id::new(
                    "test-geometry",
                ))
                .unwrap_or_default()
            });
            assert_eq!(geometry.get("Region hover").copied(), expected);
        }
    }
}
