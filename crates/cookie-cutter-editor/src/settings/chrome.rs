//! Desktop settings title, category sidebar and persistent action bar.
use egui::Vec2;
#[cfg(test)]
use egui::{Pos2, Rect};

pub use ovenling_ui::{ACCENT, BODY, PREVIEW, SIDEBAR, interaction};
pub const CATEGORIES: [(&str, &str); 9] = [
    ("capture", "Capture"),
    ("editor", "Editor"),
    ("tools", "Tools"),
    ("save", "Save"),
    ("notifications", "Notifications"),
    ("limits", "Limits"),
    ("shortcuts", "Shortcuts"),
    ("rolling_pin", "Rolling Pin"),
    ("pantry", "Pantry"),
];

pub fn icon() -> ([u32; 2], Vec<u8>) {
    let bytes = include_bytes!("../../assets/settings/cookie-cutter.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("bundled Cookie Cutter icon");
    let mut rgba = vec![0; reader.output_buffer_size().expect("icon byte count")];
    let frame = reader.next_frame(&mut rgba).expect("bundled icon pixels");
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    rgba.truncate(frame.buffer_size());
    ([frame.width, frame.height], rgba)
}

pub fn brand(ctx: &egui::Context) -> egui::TextureHandle {
    let (size, rgba) = icon();
    ctx.load_texture(
        "cookie-cutter-brand",
        egui::ColorImage::from_rgba_unmultiplied(size.map(|v| v as usize), &rgba),
        egui::TextureOptions::LINEAR,
    )
}

pub fn title(ctx: &egui::Context, brand: &egui::TextureHandle) {
    egui::TopBottomPanel::top("settings-title")
        .frame(ovenling_ui::title_frame(ctx.style().visuals.dark_mode))
        .exact_height(ovenling_ui::TITLE_HEIGHT)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                let response = ovenling_ui::identity(ui, brand.id(), "Cookie Cutter");
                crate::test_geometry::record(ctx, "Cookie Cutter icon", response.rect);
            });
        });
}

pub fn categories(ctx: &egui::Context, category: &mut &'static str) {
    let width = ovenling_ui::sidebar_width(ctx.content_rect().width());
    let panel = egui::SidePanel::left("settings-categories")
        .resizable(false)
        .exact_width(width)
        .frame(egui::Frame::new().fill(ovenling_ui::tone(ctx.style().visuals.dark_mode, SIDEBAR)))
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            egui::ScrollArea::vertical()
                .id_salt("categories")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(ovenling_ui::NAV_TOP);

                    let mut active = None;
                    for (section, name) in CATEGORIES {
                        if section == "rolling_pin" {
                            ui.add_space(9.);
                            ui.painter().hline(
                                ui.max_rect().shrink(16.).x_range(),
                                ui.cursor().top(),
                                egui::Stroke::new(
                                    1.0_f32,
                                    ui.visuals().widgets.noninteractive.bg_stroke.color,
                                ),
                            );
                            ui.add_space(10.);
                        }
                        let (_, rect) = ui.allocate_space(Vec2::new(
                            ui.available_width(),
                            ovenling_ui::ROW_HEIGHT,
                        ));
                        let id = egui::Id::new(("settings-tab", section));
                        let response = ui.interact(rect, id, egui::Sense::click());
                        if response.clicked() {
                            *category = section;
                        }
                        let selected = *category == section;
                        if selected {
                            active = Some(rect);
                        }
                        ovenling_ui::category(
                            ui,
                            &response,
                            selected,
                            name,
                            |painter, rect, color| {
                                crate::icons::paint(painter, rect, name, color);
                            },
                        );
                        if super::view::changed(ui, section, true) {
                            ovenling_ui::dirty_dot(ui, rect.right_center() - egui::vec2(13., 0.));
                        }
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::SelectableLabel,
                                ui.is_enabled(),
                                selected,
                                name,
                            )
                        });
                        crate::test_geometry::record(ctx, name, rect);
                        if response.gained_focus() {
                            response.scroll_to_me(None);
                        }
                        if response.has_focus() {
                            crate::test_geometry::record(ctx, "Focused category", rect);
                        }
                    }
                    if let Some(rect) = active {
                        ovenling_ui::marker(ui, egui::Id::new("settings-category-marker"), rect);
                    }
                });
        });
    crate::test_geometry::record(ctx, "Category sidebar", panel.response.rect);
}

#[derive(Default)]
pub struct Actions {
    pub about: bool,
    pub undo: bool,
    pub redo: bool,
    pub apply: bool,
    pub discard: bool,
}
pub struct Footer<'a> {
    pub status: &'a str,
    pub error: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_apply: bool,
    pub can_discard: bool,
    pub busy: bool,
}
pub fn footer(ctx: &egui::Context, state: Footer<'_>) -> Actions {
    let mut actions = Actions::default();
    let response = egui::TopBottomPanel::bottom("settings-footer")
        .exact_height(ovenling_ui::FOOTER_HEIGHT)
        .frame(ovenling_ui::footer_surface(ctx.style().visuals.dark_mode))
        .show(ctx, |ui| {
            ui.spacing_mut().interact_size.y = 32.;
            ui.spacing_mut().button_padding = Vec2::new(8., 4.);
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                let step = ovenling_ui::history_buttons(ui, state.can_undo, state.can_redo);
                actions.undo = step == Some(false);
                actions.redo = step == Some(true);
                let about = ovenling_ui::about_button(ui);
                crate::test_geometry::record(ctx, "About", about.rect);
                actions.about = about.clicked();
                let width = (ui.available_width() - 210.).max(80.);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 32.), egui::Sense::hover());
                let mut status_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                status_ui
                    .add(
                        egui::Label::new(
                            egui::RichText::new(state.status)
                                .size(ovenling_ui::BODY_SIZE)
                                .color(if state.error {
                                    ui.visuals().error_fg_color
                                } else {
                                    ovenling_ui::muted(ui)
                                }),
                        )
                        .truncate(),
                    )
                    .on_hover_text(state.status);
                let ovenling_ui::Buttons { apply, discard } =
                    ovenling_ui::actions(ui, state.can_apply, state.can_discard, state.busy);
                crate::test_geometry::record(ctx, "Apply settings", apply.rect);
                crate::test_geometry::record(ctx, "Discard settings", discard.rect);
                actions.apply = apply.clicked();
                actions.discard = discard.clicked();
            });
        });
    crate::test_geometry::record(ctx, "Settings footer", response.response.rect);
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed_frame(
        ctx: &egui::Context,
        brand: &egui::TextureHandle,
        category: &mut &'static str,
        width: f32,
        time: f64,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 1000.))),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                title(ctx, brand);
                categories(ctx, category);
            },
        )
    }

    fn marker(output: &egui::FullOutput) -> [Pos2; 2] {
        let lines: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke }
                    if stroke.color == ACCENT && points[0].x == points[1].x =>
                {
                    Some(*points)
                }
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 1, "tab selection must use one moving marker");
        lines[0]
    }

    fn tab_bounds(ctx: &egui::Context, name: &str) -> Rect {
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry[name];
        Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1))
    }

    #[test]
    fn integration_tabs_follow_shortcuts_in_the_sidebar() {
        let ctx = crate::ui_fonts::settings_context();
        let brand = brand(&ctx);
        let mut category = "shortcuts";
        for width in [1424., 720.] {
            timed_frame(&ctx, &brand, &mut category, width, 0.);
            let shortcuts = tab_bounds(&ctx, "Shortcuts");
            let rolling_pin = tab_bounds(&ctx, "Rolling Pin");
            let pantry = tab_bounds(&ctx, "Pantry");
            assert!(shortcuts.bottom() < rolling_pin.top());
            assert_eq!(rolling_pin.left_bottom(), pantry.left_top());
        }
        assert_eq!(
            &CATEGORIES[CATEGORIES.len() - 2..],
            &[("rolling_pin", "Rolling Pin"), ("pantry", "Pantry")]
        );
    }

    #[test]
    fn motion_category_marker_moves_between_tabs_as_one_marker() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let brand = brand(&ctx);
        let mut category = "capture";
        let initial = marker(&timed_frame(&ctx, &brand, &mut category, 1424., 0.));
        category = "save";
        timed_frame(&ctx, &brand, &mut category, 1424., 0.02);
        let moving = marker(&timed_frame(&ctx, &brand, &mut category, 1424., 0.10));
        let target = tab_bounds(&ctx, "Save");
        assert!(moving[0].y > initial[0].y && moving[0].y < target.top());
        assert!(((moving[1].y - moving[0].y) - (initial[1].y - initial[0].y)).abs() < 0.01);
        let settled = marker(&timed_frame(&ctx, &brand, &mut category, 1424., 0.5));
        assert_eq!(settled[0].y, target.top());
        assert_eq!(settled[1].y, target.bottom());
    }

    #[test]
    fn motion_category_marker_follows_narrow_sidebar_and_zero_duration_motion() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let brand = brand(&ctx);
        let mut category = "capture";
        let initial = marker(&timed_frame(&ctx, &brand, &mut category, 720., 0.));
        category = "shortcuts";
        timed_frame(&ctx, &brand, &mut category, 720., 0.02);
        let moving = marker(&timed_frame(&ctx, &brand, &mut category, 720., 0.10));
        let target = tab_bounds(&ctx, "Shortcuts");
        assert!(moving[0].y > initial[0].y && moving[0].y < target.bottom() - 1.);
        let settled = marker(&timed_frame(&ctx, &brand, &mut category, 720., 0.5));
        assert_eq!(settled[0], Pos2::new(target.left() + 2., target.top()));
        ctx.style_mut(|style| style.animation_time = 0.);
        category = "notifications";
        let immediate = marker(&timed_frame(&ctx, &brand, &mut category, 720., 0.52));
        let target = tab_bounds(&ctx, "Notifications");
        assert_eq!(immediate[0], Pos2::new(target.left() + 2., target.top()));
    }

    fn frame(
        ctx: &egui::Context,
        brand: &egui::TextureHandle,
        category: &mut &'static str,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1424., 1000.))),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                title(ctx, brand);
                categories(ctx, category);
                let border = tab_bounds(ctx, "Category sidebar").left();
                ctx.data_mut(|data| data.insert_temp(egui::Id::new("category-border"), border));
            },
        )
    }

    fn backgrounds(output: &egui::FullOutput, bounds: Rect) -> Vec<egui::epaint::RectShape> {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect.intersects(bounds) => Some(rect.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn motion_category_selection_blends_colors_and_preserves_its_hit_target() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.animation_time = 0.2);
        let brand = brand(&ctx);
        let mut category = "capture";
        let text_color = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == "Editor" => {
                        Some(text.galley.job.sections[0].format.color)
                    }
                    _ => None,
                })
                .unwrap()
        };
        let idle = frame(&ctx, &brand, &mut category, vec![]);
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let bounds = geometry["Editor"];
        category = "editor";
        frame(&ctx, &brand, &mut category, vec![]);
        frame(&ctx, &brand, &mut category, vec![]);
        let moving = frame(&ctx, &brand, &mut category, vec![]);
        assert_ne!(text_color(&moving), text_color(&idle));
        assert_ne!(text_color(&moving), ACCENT);
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        assert_eq!(geometry["Editor"], bounds);
        let mut settled = moving;
        for _ in 0..20 {
            settled = frame(&ctx, &brand, &mut category, vec![]);
        }
        assert_eq!(text_color(&settled), ACCENT);
    }

    #[test]
    fn tabs_show_hover_pressed_and_keyboard_focus_feedback() {
        let ctx = crate::ui_fonts::settings_context();
        let brand = brand(&ctx);
        let mut category = "capture";
        for _ in 0..3 {
            frame(&ctx, &brand, &mut category, vec![]);
        }
        let geometry: std::collections::BTreeMap<String, [f32; 4]> =
            ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
        let [x0, y0, x1, y1] = geometry["Editor"];
        let bounds = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)).shrink(2.);
        let idle = backgrounds(&frame(&ctx, &brand, &mut category, vec![]), bounds);
        let hover = backgrounds(
            &frame(
                &ctx,
                &brand,
                &mut category,
                vec![egui::Event::PointerMoved(bounds.center())],
            ),
            bounds,
        );
        assert_ne!(idle, hover, "hovered tabs need visible feedback");
        let pressed = backgrounds(
            &frame(
                &ctx,
                &brand,
                &mut category,
                vec![egui::Event::PointerButton {
                    pos: bounds.center(),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }],
            ),
            bounds,
        );
        assert_ne!(hover, pressed, "pressed tabs need distinct feedback");
        frame(
            &ctx,
            &brand,
            &mut category,
            vec![
                egui::Event::PointerButton {
                    pos: bounds.center(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerGone,
            ],
        );
        category = "capture";
        if let Some(id) = ctx.memory(|memory| memory.focused()) {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        // Tab through Capture to Editor.
        for _ in 0..2 {
            frame(
                &ctx,
                &brand,
                &mut category,
                vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            frame(&ctx, &brand, &mut category, vec![]);
        }
        let focused = backgrounds(&frame(&ctx, &brand, &mut category, vec![]), bounds);
        assert_ne!(idle, focused, "keyboard focus needs a visible indicator");
        frame(
            &ctx,
            &brand,
            &mut category,
            vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            category, "editor",
            "focused Editor tab must activate from the keyboard"
        );
    }

    #[test]
    fn selected_tab_marker_meets_the_sidebar_edge() {
        let ctx = crate::ui_fonts::settings_context();
        let brand = brand(&ctx);
        let mut category = "save";
        let output = frame(&ctx, &brand, &mut category, vec![]);
        let border: f32 = ctx.data(|data| data.get_temp(egui::Id::new("category-border")).unwrap());
        let marker = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke }
                    if stroke.color == ACCENT && points[0].x == points[1].x =>
                {
                    Some(points[0].x)
                }
                _ => None,
            })
            .expect("selected tab marker");
        assert!(
            (marker - 2. - border).abs() <= 1.,
            "marker {marker} leaves a gap before border {border}"
        );
    }
}
