//! Numeric controls and wheel shortcuts share the same visible ordering and units.
use cookie_cutter_core::{ToolKind, config::ToolDefaults};
use egui::{Context, Modifiers, MouseWheelUnit};

pub struct Number<'a> {
    label: &'static str,
    value: &'a mut f64,
    min: f64,
    max: f64,
    percent: bool,
    integer: bool,
}
impl<'a> Number<'a> {
    pub fn new(label: &'static str, value: &'a mut f64, min: f64, max: f64) -> Self {
        Self {
            label,
            value,
            min,
            max,
            percent: false,
            integer: false,
        }
    }
    pub fn percent(label: &'static str, value: &'a mut f64) -> Self {
        Self {
            label,
            value,
            min: 0.,
            max: 1.,
            percent: true,
            integer: false,
        }
    }
    fn integer(label: &'static str, value: &'a mut f64, min: f64, max: f64) -> Self {
        Self {
            integer: true,
            ..Self::new(label, value, min, max)
        }
    }
    fn scale(&self) -> f64 {
        if self.percent { 100. } else { 1. }
    }
    fn step(&mut self, steps: f64) {
        let scale = self.scale();
        *self.value = ((*self.value * scale + steps).round() / scale).clamp(self.min, self.max);
    }
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let scale = self.scale();
        let mut value = *self.value * scale;
        ui.horizontal(|ui| {
            ui.label(match self.label {
                "Start stroke" | "End stroke" => "Stroke",
                "Start opacity" | "End opacity" => "Opacity",
                "Start head size" | "End head size" => "Head size",
                label => label,
            });
            let response = if self.integer {
                let mut count = value.round() as i64;
                let response = ui.add(
                    egui::DragValue::new(&mut count)
                        .range(self.min as i64..=self.max as i64)
                        .speed(1.),
                );
                if response.changed() {
                    value = count as f64;
                }
                response
            } else {
                ui.add(
                    egui::DragValue::new(&mut value)
                        .range(self.min * scale..=self.max * scale)
                        .speed(1.)
                        .suffix(if self.percent { "%" } else { "" }),
                )
            };
            crate::test_geometry::record(ui.ctx(), self.label, response.rect);
            if response.changed() {
                *self.value = value / scale;
            }
        });
        ui.add_space(8.);
    }
}

pub fn numbers(tool: ToolKind, d: &mut ToolDefaults) -> Vec<Number<'_>> {
    use Number as N;
    let arrow_opacity = d.arrow.opacity;
    let arrow_size = d.arrow.head_size;
    match tool {
        ToolKind::Pencil => vec![
            N::new("Size", &mut d.pencil.width, 0.25, 512.),
            N::percent("Opacity", &mut d.pencil.opacity),
        ],
        ToolKind::Brush => vec![
            N::new("Size", &mut d.brush.size, 0.25, 1024.),
            N::percent("Hardness", &mut d.brush.hardness),
            N::percent("Opacity", &mut d.brush.opacity),
        ],
        ToolKind::Rectangle | ToolKind::Ellipse => {
            let s = if tool == ToolKind::Rectangle {
                &mut d.rectangle
            } else {
                &mut d.ellipse
            };
            let mut result = vec![N::new("Stroke", &mut s.stroke_width, 0., 512.)];
            if tool == ToolKind::Rectangle {
                match s.shape {
                    cookie_cutter_core::config::ShapeKind::Star
                    | cookie_cutter_core::config::ShapeKind::Polygon => {
                        result.push(N::integer("Sides", &mut s.sides, 3., 32.))
                    }
                    cookie_cutter_core::config::ShapeKind::Rectangle => {
                        result.push(N::new("Corners", &mut s.corner_radius, 0., 4096.))
                    }
                    _ => {}
                }
            }
            result.push(N::percent("Stroke opacity", &mut s.stroke_opacity));
            result.push(N::percent("Fill opacity", &mut s.fill_opacity));
            result
        }
        ToolKind::Arrow => vec![
            N::new("Start stroke", &mut d.arrow.stroke_width, 0., 512.),
            N::percent("Start opacity", &mut d.arrow.opacity),
            N::new("Start head size", &mut d.arrow.head_size, 1., 2048.),
            N::new("End stroke", &mut d.arrow.end_stroke_width, 0., 512.),
            N::percent(
                "End opacity",
                d.arrow.end_opacity.get_or_insert(arrow_opacity),
            ),
            N::new(
                "End head size",
                d.arrow.end_head_size.get_or_insert(arrow_size),
                1.,
                2048.,
            ),
        ],
        ToolKind::Step => vec![N::new("Size", &mut d.step.diameter, 4., 2048.)],
        ToolKind::Text => vec![
            N::new("Size", &mut d.text.font_size, 1., 2048.),
            N::percent("Opacity", &mut d.text.opacity),
        ],
        ToolKind::Highlight => vec![
            N::percent("Dim", &mut d.highlight.opacity),
            N::new("Corners", &mut d.highlight.corner_radius, 0., 4096.),
        ],
        ToolKind::BlurHighlight => vec![
            N::new("Radius", &mut d.blur_highlight.radius, 0.5, 1024.),
            N::new("Corners", &mut d.blur_highlight.corner_radius, 0., 4096.),
        ],
        ToolKind::Blur => vec![N::new("Radius", &mut d.blur.radius, 0.5, 1024.)],
        ToolKind::Pixelate => vec![N::new("Block", &mut d.pixelate.block_size, 1., 1024.)],
        ToolKind::Eraser => vec![
            N::new("Size", &mut d.eraser.width, 0.25, 1024.),
            N::percent("Hardness", &mut d.eraser.hardness),
        ],
        _ => vec![],
    }
}

/// Color opacity lives in the color picker; keep wheel shortcut slots unchanged.
pub fn panel_numbers(tool: ToolKind, d: &mut ToolDefaults) -> Vec<Number<'_>> {
    numbers(tool, d)
        .into_iter()
        .filter(|number| {
            !matches!(
                number.label,
                "Opacity" | "Stroke opacity" | "Fill opacity" | "Start opacity" | "End opacity"
            )
        })
        .collect()
}

pub fn scroll(
    ctx: &Context,
    tool: ToolKind,
    defaults: &mut ToolDefaults,
    unit: MouseWheelUnit,
    delta: f32,
    modifiers: Modifiers,
) -> bool {
    let slot = match (modifiers.shift, modifiers.alt, modifiers.ctrl) {
        (false, false, false) => 0,
        (true, false, false) => 1,
        (false, true, false) => 2,
        (false, false, true) => 3,
        _ => return false,
    };
    let mut parameters = numbers(tool, defaults);
    let Some(parameter) = parameters.get_mut(slot) else {
        return false;
    };
    let key = egui::Id::new(("parameter-wheel", format!("{tool:?}"), slot));
    let steps = wheel_steps(ctx, key, unit, delta);
    let before = *parameter.value;
    if steps != 0. {
        parameter.step(steps);
    }
    *parameter.value != before
}

pub fn wheel_steps(ctx: &Context, key: egui::Id, unit: MouseWheelUnit, delta: f32) -> f64 {
    if !delta.is_finite() {
        return 0.;
    }
    let delta = f64::from(delta)
        * match unit {
            MouseWheelUnit::Line => 1.,
            MouseWheelUnit::Point => 1. / 15.,
            MouseWheelUnit::Page => 10.,
        };
    ctx.data_mut(|data| {
        let pending = data.get_temp::<f64>(key).unwrap_or_default() + delta;
        let steps = pending.trunc();
        data.insert_temp(key, pending - steps);
        steps.clamp(-4096., 4096.)
    })
}

/// Resolve installed families only when the Text controls are first opened.
#[cfg(not(windows))]
pub fn font_families() -> &'static [String] {
    use pango::prelude::*;
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut names: Vec<String> = pangocairo::FontMap::default()
            .list_families()
            .iter()
            .map(|f| f.name().to_string())
            .collect();
        names.extend(["sans-serif".into(), "serif".into(), "monospace".into()]);
        names.sort_by_key(|s| s.to_lowercase());
        names.dedup();
        names
    })
}

#[cfg(windows)]
pub fn font_families() -> &'static [String] {
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FAMILIES.get_or_init(cookie_cutter_render::installed_font_families)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_shape_side_counts_commit_as_integers() {
        let ctx = crate::ui_fonts::context();
        let mut defaults = ToolDefaults::default();
        defaults.rectangle.shape = cookie_cutter_core::config::ShapeKind::Star;
        let stroke = defaults.rectangle.stroke_width;
        let frame = |defaults: &mut ToolDefaults, events: Vec<egui::Event>, modifiers| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600., 400.),
                    )),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        for mut number in panel_numbers(ToolKind::Rectangle, defaults) {
                            number.show(ui);
                        }
                    });
                },
            );
        };
        for _ in 0..3 {
            frame(&mut defaults, vec![], Modifiers::NONE);
        }
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let rect = geometry["Sides"];
        let pos = egui::pos2((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
        for pressed in [true, false] {
            frame(
                &mut defaults,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
                Modifiers::NONE,
            );
        }
        frame(
            &mut defaults,
            vec![egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            }],
            Modifiers::CTRL,
        );
        frame(
            &mut defaults,
            vec![
                egui::Event::Text("6.7".into()),
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            Modifiers::NONE,
        );
        assert_eq!(defaults.rectangle.sides.fract(), 0.);
        assert!((3. ..=32.).contains(&defaults.rectangle.sides));
        assert_eq!(defaults.rectangle.stroke_width, stroke);
    }

    #[test]
    fn wheel_uses_visible_order_whole_units_and_percentage_points() {
        let ctx = crate::ui_fonts::context();
        let mut d = ToolDefaults::default();
        d.rectangle.stroke_width = 4.;
        d.rectangle.corner_radius = 6.;
        d.rectangle.stroke_opacity = 0.6;
        d.rectangle.fill_opacity = 0.2;
        for modifiers in [
            Modifiers::NONE,
            Modifiers::SHIFT,
            Modifiers::ALT,
            Modifiers::CTRL,
        ] {
            assert!(scroll(
                &ctx,
                ToolKind::Rectangle,
                &mut d,
                MouseWheelUnit::Line,
                1.,
                modifiers
            ));
        }
        assert_eq!(d.rectangle.stroke_width, 5.);
        assert_eq!(d.rectangle.corner_radius, 7.);
        assert_eq!(d.rectangle.stroke_opacity, 0.61);
        assert_eq!(d.rectangle.fill_opacity, 0.21);
        let original = d.clone();
        assert!(!scroll(
            &ctx,
            ToolKind::Step,
            &mut d,
            MouseWheelUnit::Line,
            1.,
            Modifiers::SHIFT
        ));
        assert_eq!(original, d);
    }
    #[test]
    fn continuous_wheel_accumulates_notches_and_respects_limits() {
        let ctx = crate::ui_fonts::context();
        let mut d = ToolDefaults::default();
        d.step.diameter = 28.;
        for _ in 0..2 {
            assert!(!scroll(
                &ctx,
                ToolKind::Step,
                &mut d,
                MouseWheelUnit::Point,
                5.,
                Modifiers::NONE
            ));
        }
        assert!(scroll(
            &ctx,
            ToolKind::Step,
            &mut d,
            MouseWheelUnit::Point,
            5.,
            Modifiers::NONE
        ));
        assert_eq!(d.step.diameter, 29.);
        assert!(scroll(
            &ctx,
            ToolKind::Step,
            &mut d,
            MouseWheelUnit::Line,
            -10000.,
            Modifiers::NONE
        ));
        assert_eq!(d.step.diameter, 4.);
    }
}
