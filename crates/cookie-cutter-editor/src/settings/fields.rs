//! Schema-wide native controls. Human labels and domain-specific editors keep TOML out of the UI.
use super::widgets;
use cookie_cutter_core::{TextAlignment, config::VerticalAlignment};
use toml::{Value, map::Map};

pub const TOOLS: [(&str, &str); 22] = [
    ("qr", "QR"),
    ("pencil", "Pencil"),
    ("brush", "Brush"),
    ("rectangle", "Rectangle"),
    ("star", "Star"),
    ("heart", "Heart"),
    ("polygon", "N-gon"),
    ("triangle", "Triangle"),
    ("diamond", "Diamond"),
    ("hexagon", "Hexagon"),
    ("ellipse", "Ellipse"),
    ("arrow", "Arrow"),
    ("step", "Step"),
    ("text", "Text"),
    ("highlight", "Highlight"),
    ("blur_highlight", "Blur highlight"),
    ("blur", "Blur"),
    ("smart_censor", "Smart censor"),
    ("pixelate", "Pixelate"),
    ("strong_blur", "Strong blur"),
    ("strong_pixelate", "Strong pixelate"),
    ("eraser", "Eraser"),
];

/// Shapes share their appearance defaults; Smart censor has no parameters.
pub fn tool_section(tool: &str) -> Option<&str> {
    match tool {
        "rectangle" | "star" | "heart" | "polygon" | "triangle" | "diamond" | "hexagon" => {
            Some("rectangle")
        }
        "smart_censor" => None,
        tool if TOOLS.iter().any(|(key, _)| *key == tool) => Some(tool),
        _ => None,
    }
}

pub fn label(key: &str) -> String {
    let exact = match key {
        "qr" => "QR",
        "pointer" => "Select",
        "polygon" => "N-gon",
        "dim_amount" => "Dim outside selection",
        "capture_timeout_ms" => "Capture timeout",
        "timeout_ms" => "Timeout",
        "maximum_image_memory_mib" => "Maximum image memory",
        "include_rolling_pin" => "Include Rolling Pin images",
        "preferred_backend" => "Capture backend",
        "easy_window_section_selection" => "Easy section selection",
        "easy_section_selection_timeout_ms" => "Section analysis time budget",
        "maximum_easy_section_selection_windows" => "Maximum windows to inspect",
        "maximum_easy_section_selection_sections" => "Maximum section suggestions",
        "width" => "Size",
        "filename" => "Filename pattern",
        "file_mode" => "File permissions",
        "cap" => "Stroke ends",
        "hit_slop" => "Handle grab area",
        "opacity" => "Opacity",
        "end_color" => "End color & opacity",
        "stroke_color" => "Stroke color & opacity",
        "text_color" => "Text color & opacity",
        "fill_color" => "Fill color & opacity",
        "color" => "Color & opacity",
        "step_counter_start" => "First step number",
        "show_copy" => "Show Copy",
        "show_save" => "Show Save",
        "show_save_as" => "Show Save As",
        "show_pin" => "Show Pin",
        "separate_region_actions" => "Separate region actions",
        "padding_outline_color" => "Padding outline color & opacity",
        "padding_background_color" => "Padding background color & opacity",
        "shape" => "Default shape",
        "sides" => "Points / sides",
        "maximum_scene_objects" => "Maximum annotations",
        "enable" => "Enable integration",
        "shelf" => "Shelf",
        "command" => "Executable",
        _ => "",
    };
    if !exact.is_empty() {
        return exact.into();
    }
    let mut text = key.replace(['_', '-'], " ");
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

pub(super) fn field_label(key: &str, section: &str) -> String {
    match (section, key) {
        ("pantry", "enable") => "Enable Pantry integration".into(),
        ("pantry", "command") => "Pantry executable".into(),
        ("rolling_pin", "enable") => "Enable Rolling Pin integration".into(),
        ("rolling_pin", "command") => "Rolling Pin executable".into(),
        _ => label(key),
    }
}

fn choices(key: &str) -> &'static [&'static str] {
    match key {
        "preferred_backend" => &["auto", "ext-image-copy", "wlr-screencopy", "portal"],
        "target_transition_easing" => {
            &["smoothstep", "linear", "ease-in", "ease-out", "ease-in-out"]
        }
        "toolbar_layout" => &["spacious", "compact"],
        "default_tool" => &[
            "region",
            "pointer",
            "qr",
            "pencil",
            "brush",
            "rectangle",
            "ellipse",
            "arrow",
            "step",
            "text",
            "highlight",
            "blur-highlight",
            "blur",
            "smart-censor",
            "pixelate",
            "strong-blur",
            "strong-pixelate",
            "eraser",
        ],
        "shape" => &[
            "rectangle",
            "star",
            "heart",
            "polygon",
            "triangle",
            "diamond",
            "hexagon",
        ],
        "cap" => &["round", "square"],
        "head_style" | "start_head_style" => {
            &["none", "filled", "open", "circle", "diamond", "bar"]
        }
        "weight" => &["light", "normal", "medium", "semibold", "bold", "black"],
        _ => &[],
    }
}

fn range(key: &str, section: &str) -> (f64, f64) {
    match key {
        "dim_amount" | "opacity" | "end_opacity" | "stroke_opacity" | "fill_opacity"
        | "hardness" | "smoothing" => (0., 1.),
        "width" | "stroke_width" | "end_stroke_width" => (
            if key == "width" { 0.25 } else { 0. },
            if section.ends_with("eraser") {
                1024.
            } else {
                512.
            },
        ),
        "size" => (0.25, 1024.),
        "radius" => (0.5, 1024.),
        "block_size" => (1., 1024.),
        "corner_radius" => (0., 4096.),
        "sides" => (3., 32.),
        "font_size" | "head_size" | "end_head_size" => (1., 2048.),
        "diameter" => (4., 2048.),
        "handle_size" => (1., 128.),
        "hit_slop" => (0., 128.),
        "minimum_region_size" => (1., 4096.),
        "selection_animation_speed" => (0., 10000.),
        "capture_timeout_ms" => (100., 30000.),
        "easy_section_selection_timeout_ms" => (1., 30000.),
        "maximum_easy_section_selection_windows" => (1., 4096.),
        "maximum_easy_section_selection_sections" => (1., 16384.),
        "timeout_ms" | "target_transition_ms" => (0., 60000.),
        "undo_limit" => (1., 10000.),
        "maximum_capture_megapixels" | "maximum_export_megapixels" => (1., 16384.),
        "maximum_image_dimension" | "maximum_scene_objects" => (1., 1000000.),
        "maximum_image_memory_mib" => (1., 1048576.),
        "maximum_text_bytes" => (1., 16777216.),
        _ => (0., i64::MAX as f64),
    }
}

fn suffix(key: &str) -> &'static str {
    if key.ends_with("_ms") {
        " ms"
    } else if key.ends_with("_megapixels") {
        " MP"
    } else if key.ends_with("_mib") {
        " MiB"
    } else if key.ends_with("_bytes") {
        " bytes"
    } else if key.ends_with("_scale") {
        "×"
    } else if matches!(
        key,
        "width"
            | "size"
            | "stroke_width"
            | "end_stroke_width"
            | "font_size"
            | "head_size"
            | "end_head_size"
            | "radius"
            | "corner_radius"
            | "diameter"
            | "block_size"
            | "handle_size"
            | "hit_slop"
            | "minimum_region_size"
    ) {
        " px"
    } else {
        ""
    }
}

fn percent(key: &str) -> bool {
    key.contains("opacity") || matches!(key, "hardness" | "smoothing" | "dim_amount")
}

#[cfg(test)]
pub fn controls(ui: &mut egui::Ui, table: &mut Map<String, Value>, section: &str) {
    ui.scope(|ui| controls_inner(ui, table, section, None, None));
}

pub fn section_controls(
    ui: &mut egui::Ui,
    table: &mut Map<String, Value>,
    section: &str,
    keys: &[&str],
) {
    controls_inner(ui, table, section, None, Some(keys));
}

pub(super) fn tool_groups(
    selected_tool: &str,
) -> &'static [(&'static str, &'static [&'static str])] {
    match selected_tool {
        "arrow" => &[
            ("Stroke", &["color", "opacity", "stroke_width"]),
            (
                "End stroke",
                &["end_color", "end_opacity", "end_stroke_width"],
            ),
            ("Start head", &["start_head_style", "head_size"]),
            ("End head", &["head_style", "end_head_size"]),
        ],
        "text" => &[
            ("Font", &["font_family", "font_size", "weight"]),
            (
                "Appearance",
                &["color", "opacity", "alignment", "vertical_alignment"],
            ),
        ],
        "rectangle" | "ellipse" | "star" | "heart" | "polygon" | "triangle" | "diamond"
        | "hexagon" => &[
            (
                "Stroke",
                &["stroke_color", "stroke_opacity", "stroke_width"],
            ),
            ("Fill", &["fill_color", "fill_opacity"]),
            ("Shape", &["shape", "sides", "corner_radius"]),
        ],
        "pencil" => &[
            ("Stroke", &["color", "opacity", "width", "cap"]),
            ("Smoothing", &["smoothing"]),
        ],
        "brush" => &[
            ("Appearance", &["color", "opacity"]),
            ("Brush", &["size", "hardness"]),
        ],
        "step" => &[
            ("Marker", &["fill_color", "diameter"]),
            ("Label", &["text_color"]),
        ],
        "blur_highlight" => &[("Blur", &["radius"]), ("Shape", &["corner_radius"])],
        "highlight" => &[("Appearance", &["opacity", "corner_radius"])],
        "qr" => &[("Appearance", &["color"])],
        "eraser" => &[("Eraser", &["width", "hardness"])],
        _ => &[("Strength", &["radius", "block_size"])],
    }
}

pub fn tool_controls(
    ui: &mut egui::Ui,
    table: &mut Map<String, Value>,
    section: &str,
    selected_tool: &str,
) {
    let groups = tool_groups(selected_tool);
    let groups: Vec<_> = groups
        .iter()
        .filter(|(_, keys)| {
            keys.iter().any(|key| {
                table.contains_key(*key) && field_visible(key, table, section, Some(selected_tool))
            })
        })
        .collect();
    let titles: Vec<_> = groups.iter().map(|(title, _)| *title).collect();
    widgets::groups(ui, &titles, "Tool section", |ui, index| {
        controls_inner(
            ui,
            table,
            section,
            Some(selected_tool),
            Some(groups[index].1),
        );
    });
}

fn field_visible(
    key: &str,
    table: &Map<String, Value>,
    section: &str,
    selected_tool: Option<&str>,
) -> bool {
    if matches!(
        key,
        "schema_version" | "vertical_alignment" | "disabled_tools"
    ) {
        return false;
    }
    let rectangle = section.ends_with(".rectangle");
    let ellipse = section.ends_with(".ellipse");
    let shape = selected_tool
        .or_else(|| table.get("shape").and_then(Value::as_str))
        .unwrap_or("rectangle");
    match key {
        "shape" if rectangle || ellipse => {
            rectangle && selected_tool.is_none_or(|tool| tool == "rectangle")
        }
        "sides" if rectangle || ellipse => rectangle && matches!(shape, "star" | "polygon"),
        "corner_radius" if rectangle || ellipse => rectangle && shape == "rectangle",
        _ => true,
    }
}

fn controls_inner(
    ui: &mut egui::Ui,
    table: &mut Map<String, Value>,
    section: &str,
    selected_tool: Option<&str>,
    only: Option<&[&str]>,
) {
    ui.spacing_mut().item_spacing.y = 0.;
    let defaults =
        ui.data(|d| d.get_temp::<std::sync::Arc<Value>>(egui::Id::new("inherited-settings")));
    let base = defaults.as_deref().and_then(|v| {
        let timeout = v
            .get("notifications")
            .and_then(|n| n.get("timeout_ms"))
            .and_then(Value::as_integer)
            .unwrap_or(3000);
        let source = section
            .split('.')
            .try_fold(v, |v, k| v.get(k))?
            .as_table()?;
        Some(complete(source, section, timeout))
    });
    let mut keys: Vec<_> = table
        .iter()
        .filter(|(_, value)| !value.is_table())
        .map(|(key, _)| key.clone())
        .collect();
    let order = [
        "font_family",
        "font_size",
        "weight",
        "color",
        "alignment",
        "width",
        "size",
        "hardness",
        "smoothing",
        "cap",
        "shape",
        "sides",
        "stroke_width",
        "stroke_color",
        "fill_color",
        "corner_radius",
        "end_stroke_width",
        "end_color",
        "start_head_style",
        "head_style",
        "head_size",
        "end_head_size",
    ];
    keys.sort_by_key(|key| {
        only.unwrap_or(&order)
            .iter()
            .position(|candidate| *candidate == key.as_str())
            .unwrap_or(order.len())
    });
    for key in keys {
        if only.is_some_and(|keys| !keys.contains(&key.as_str()))
            || !field_visible(&key, table, section, selected_tool)
        {
            continue;
        }
        let paired_color = match key.as_str() {
            "opacity" => "color",
            "stroke_opacity" => "stroke_color",
            "fill_opacity" => "fill_color",
            "end_opacity" => "end_color",
            _ => "",
        };
        if !paired_color.is_empty() && table.contains_key(paired_color) {
            continue;
        }
        let row = ui
            .push_id((section, &key), |ui| {
                let base = base.as_ref();
                let pair = match key.as_str() {
                    "alignment" => "vertical_alignment",
                    "color" => "opacity",
                    "stroke_color" => "stroke_opacity",
                    "fill_color" => "fill_opacity",
                    "end_color" => "end_opacity",
                    _ => "",
                };
                let draw = |ui: &mut egui::Ui, table: &mut Map<String, Value>| {
                    if key == "alignment" {
                        widgets::form_field(ui, "Alignment", None, false, |ui| {
                            let mut h = match table.get("alignment").and_then(Value::as_str) {
                                Some("center") => TextAlignment::Center,
                                Some("right") => TextAlignment::Right,
                                _ => TextAlignment::Left,
                            };
                            let mut v =
                                match table.get("vertical_alignment").and_then(Value::as_str) {
                                    Some("middle") => VerticalAlignment::Middle,
                                    Some("bottom") => VerticalAlignment::Bottom,
                                    _ => VerticalAlignment::Top,
                                };
                            let before = (h, v);
                            let width = ui.available_width();
                            crate::alignment::show_sized(
                                ui,
                                &mut h,
                                &mut v,
                                width,
                                egui::Vec2::new(116., 94.),
                                false,
                            );
                            if before != (h, v) {
                                table.insert(
                                    "alignment".into(),
                                    Value::String(
                                        match h {
                                            TextAlignment::Left => "left",
                                            TextAlignment::Center => "center",
                                            TextAlignment::Right => "right",
                                        }
                                        .into(),
                                    ),
                                );
                                table.insert(
                                    "vertical_alignment".into(),
                                    Value::String(
                                        match v {
                                            VerticalAlignment::Top => "top",
                                            VerticalAlignment::Middle => "middle",
                                            VerticalAlignment::Bottom => "bottom",
                                        }
                                        .into(),
                                    ),
                                );
                            }
                        });
                    } else if key.ends_with("color") {
                        widgets::form_field(ui, &label(&key), None, false, |ui| {
                            color_control(ui, table, &key)
                        });
                    } else {
                        if let Some(value) = table.get_mut(&key) {
                            edit(ui, &key, value, section);
                        }
                    }
                };
                if let Some(default) = base.and_then(|v| v.get(&key)) {
                    let paired = base
                        .and_then(|v| v.get(pair))
                        .filter(|_| table.contains_key(pair));
                    let enabled = table.get(&key) != Some(default)
                        || paired.is_some_and(|v| table.get(pair) != Some(v));
                    let (_, reset) =
                        ovenling_ui::reset_row(ui, enabled, &default.to_string(), |ui| {
                            draw(ui, table)
                        });
                    ovenling_ui::named_button(
                        &reset,
                        &format!("Reset {}", field_label(&key, section)),
                    );
                    if reset.clicked() {
                        table.insert(key.clone(), default.clone());
                        if let Some(v) = paired {
                            table.insert(pair.into(), v.clone());
                        }
                    }
                } else {
                    draw(ui, table);
                }
            })
            .response
            .rect;
        let path = format!("{section}.{key}");
        if super::view::changed(ui, &path, false) {
            ovenling_ui::dirty_dot(ui, row.left_center() - egui::vec2(9., 0.));
        }
    }
}

fn color_control(ui: &mut egui::Ui, table: &mut Map<String, Value>, key: &str) {
    let opacity_key = match key {
        "color" => "opacity",
        "stroke_color" => "stroke_opacity",
        "fill_color" => "fill_opacity",
        "end_color" => "end_opacity",
        _ => "",
    };
    let text = table
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("#ffffff")
        .to_owned();
    let separate = table.get(opacity_key).and_then(Value::as_float);
    if let Some(hsv) = color_button(ui, &label(key), &text, separate) {
        let [r, g, b, a] = hsv.to_srgba_unmultiplied();
        if separate.is_some() {
            table.insert(key.into(), Value::String(format!("#{r:02x}{g:02x}{b:02x}")));
            table.insert(opacity_key.into(), Value::Float(f64::from(hsv.a)));
        } else {
            table.insert(
                key.into(),
                Value::String(format!("#{r:02x}{g:02x}{b:02x}{a:02x}")),
            );
        }
    }
}

/// Shared color/opacity picker, also used for individual outline palette entries.
pub(super) fn color_button(
    ui: &mut egui::Ui,
    title: &str,
    text: &str,
    separate: Option<f64>,
) -> Option<egui::ecolor::Hsva> {
    let bytes = color_bytes(text);
    let mut hsv = egui::ecolor::Hsva::from_srgba_unmultiplied(bytes);
    hsv.a = (f64::from(bytes[3]) / 255. * separate.unwrap_or(1.)).clamp(0., 1.) as f32;
    let id = ui.id().with("color-state");
    if let Some(previous) = ui.ctx().data(|d| d.get_temp::<egui::ecolor::Hsva>(id))
        && previous.to_srgba_unmultiplied()[..3] == bytes[..3]
        && previous.a == hsv.a
    {
        hsv = previous;
    }
    let width = ui.available_width();
    let show_opacity = width >= 190.;
    let body_id = egui::Id::new("settings-color-body");
    let result = egui::Button::new(egui::Atom::custom(body_id, egui::Vec2::ZERO))
        .min_size(egui::Vec2::new(width, widgets::CONTROL_HEIGHT))
        .atom_ui(ui);
    {
        let rect = result.response.rect;
        let color = ui.visuals().text_color();
        let swatch = egui::Rect::from_center_size(
            egui::Pos2::new(rect.left() + 17., rect.center().y),
            egui::Vec2::splat(20.),
        );
        egui::color_picker::show_color_at(ui.painter(), hsv.into(), swatch);
        ui.painter().text(
            egui::Pos2::new(rect.left() + 34., rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!("#{:02X}{:02X}{:02X}", bytes[0], bytes[1], bytes[2]),
            egui::FontId::proportional(ovenling_ui::BODY_SIZE),
            color,
        );
        if show_opacity {
            ui.painter().vline(
                rect.right() - 88.,
                rect.center().y - 13. ..=rect.center().y + 13.,
                egui::Stroke::new(1.0_f32, ui.visuals().widgets.inactive.bg_stroke.color),
            );
            ui.painter().text(
                egui::Pos2::new(rect.right() - 60., rect.center().y),
                egui::Align2::CENTER_CENTER,
                format!("{:.0}%", hsv.a * 100.),
                egui::FontId::proportional(15.),
                color,
            );
        }
        crate::icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::Pos2::new(rect.right() - 16., rect.center().y),
                egui::Vec2::splat(14.),
            ),
            "Menu arrow",
            color,
        );
    }
    result.response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("{title}: {text}, {:.0}%", hsv.a * 100.),
        )
    });
    crate::test_geometry::record(ui.ctx(), title, result.response.rect);
    result
        .response
        .clone()
        .on_hover_text(format!("{title}: {text}, {:.0}% opacity", hsv.a * 100.));
    let changed = ovenling_ui::color_popup(ui, result.response, &mut hsv).changed();
    if changed {
        ui.ctx().data_mut(|d| d.insert_temp(id, hsv));
    }
    changed.then_some(hsv)
}

pub fn color_bytes(text: &str) -> [u8; 4] {
    let hex = text.trim_start_matches('#');
    let mut bytes = [255; 4];
    for (i, byte) in bytes.iter_mut().enumerate() {
        if let Some(part) = hex.get(i * 2..i * 2 + 2) {
            *byte = u8::from_str_radix(part, 16).unwrap_or(255);
        }
    }
    bytes
}

fn edit(ui: &mut egui::Ui, key: &str, value: &mut Value, section: &str) {
    #[cfg(not(windows))]
    if key == "file_mode"
        && let Value::String(mode) = value
    {
        super::permissions::show(ui, mode);
        return;
    }
    if let Value::Array(values) = value {
        super::outlines::show(ui, key, values);
        return;
    }
    if let Value::Boolean(value) = value {
        widgets::toggle(ui, value, &field_label(key, section));
        ui.add_space(6.);
        return;
    }
    let title = field_label(key, section);
    // Paths, templates and message bodies need more room than scalar values.
    let wide = matches!(key, "directory" | "filename" | "body" | "title" | "command");
    widgets::form_field(ui, &title, help(key, section), wide, |ui| match value {
        Value::Integer(value) => {
            let (min, max) = range(key, section);
            widgets::number(ui, &title, value, min as i64..=max as i64, 1., suffix(key));
        }
        Value::Float(value) => {
            let (min, max) = range(key, section);
            if key == "dim_amount" {
                let mut percent = *value * 100.;
                ui.spacing_mut().slider_width = (ui.available_width() - 62.).max(48.);
                ui.visuals_mut().selection.bg_fill = super::chrome::ACCENT;
                ui.spacing_mut().slider_rail_height = 4.;
                ui.visuals_mut().widgets.inactive.bg_fill = ovenling_ui::muted(ui);
                ui.visuals_mut().widgets.inactive.fg_stroke =
                    egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
                ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
                ui.spacing_mut().interact_size.y = 20.;
                let response = ui.add(
                    egui::Slider::new(&mut percent, 0. ..=100.)
                        .handle_shape(egui::style::HandleShape::Circle)
                        .max_decimals(1)
                        .suffix("%")
                        .step_by(1.)
                        .trailing_fill(true),
                );
                if response.changed() {
                    *value = percent / 100.;
                }
                ui.ctx()
                    .accesskit_node_builder(response.id, |node| node.set_label(title.as_str()));
                ovenling_ui::focus_ring(ui, &response);
                crate::test_geometry::record(ui.ctx(), &title, response.rect);
            } else if key == "sides" {
                let mut display = value.round() as i64;
                if widgets::number(ui, &title, &mut display, min as i64..=max as i64, 1., "")
                    .changed()
                {
                    *value = display as f64;
                }
            } else if percent(key) {
                let mut display = *value * 100.;
                if widgets::number(ui, &title, &mut display, min * 100. ..=max * 100., 1., "%")
                    .changed()
                {
                    *value = display / 100.;
                }
            } else {
                widgets::number(
                    ui,
                    &title,
                    value,
                    min..=max,
                    if max <= 32. { 0.01 } else { 1. },
                    suffix(key),
                );
            }
        }
        Value::String(text) => {
            if key == "font_family" {
                font_family(ui, text);
                return;
            }
            let options = choices(key);
            if options.is_empty() {
                let response = ui.add_sized(
                    [ui.available_width(), widgets::CONTROL_HEIGHT],
                    ovenling_ui::text(text, "")
                        .hint_text(if section == "pantry" && key == "shelf" {
                            "Default or inherited shelf"
                        } else {
                            ""
                        })
                        .margin(egui::Margin::symmetric(8, 5))
                        .vertical_align(egui::Align::Center),
                );
                ui.ctx()
                    .accesskit_node_builder(response.id, |node| node.set_label(title.as_str()));
                ovenling_ui::focus_ring(ui, &response);
                crate::test_geometry::record(ui.ctx(), &title, response.rect);
            } else {
                let response = egui::ComboBox::from_id_salt(key)
                    .icon(ovenling_ui::chevron)
                    .selected_text(if text == "auto" {
                        "Automatic".into()
                    } else {
                        label(text)
                    })
                    .width(ui.available_width())
                    .truncate()
                    .show_ui(ui, |ui| {
                        for option in options {
                            ui.selectable_value(
                                text,
                                (*option).into(),
                                if *option == "auto" {
                                    "Automatic".into()
                                } else {
                                    label(option)
                                },
                            );
                        }
                    });
                ui.ctx()
                    .accesskit_node_builder(response.response.id, |node| {
                        node.set_label(title.as_str())
                    });
                ovenling_ui::focus_ring(ui, &response.response);
                crate::test_geometry::record(ui.ctx(), &title, response.response.rect);
            }
        }
        _ => {}
    });
}

fn help(key: &str, section: &str) -> Option<&'static str> {
    match key {
        "separate_region_actions" => {
            Some("Offer separate exports for multiple independent groups of selected regions.")
        }
        #[cfg(windows)]
        "directory" => {
            Some("Use xdg-pictures:Screenshots for a folder under Pictures. Date tokens use UTC.")
        }
        #[cfg(not(windows))]
        "directory" => Some(
            "Use an XDG path, such as xdg-pictures:Screenshots/{year}/{month}/{day}. Dates use UTC.",
        ),
        "filename" => Some("Use {date} and {time}; the file must end in .png."),
        "title" | "body" => Some("You can use {action} and {message}."),
        "shape" => Some("Shape selected when this profile is activated."),
        "shelf" => Some(
            "Leave empty to use the inherited shelf, or Pantry's default if none is configured.",
        ),
        "command" if section == "rolling_pin" => Some(
            "Executable name or full path. Install Rolling Pin separately; do not include arguments.",
        ),
        "command" => Some(
            "Executable name or full path. Install Pantry separately; do not include arguments.",
        ),
        _ => None,
    }
}

fn font_family(ui: &mut egui::Ui, family: &mut String) {
    #[cfg(not(windows))]
    use pango::prelude::*;
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let names = FAMILIES.get_or_init(|| {
        #[cfg(windows)]
        let mut names = cookie_cutter_render::installed_font_families();
        #[cfg(not(windows))]
        let mut names: Vec<String> = pangocairo::FontMap::default()
            .list_families()
            .iter()
            .map(|f| f.name().to_string())
            .collect();
        names.extend(["sans-serif".into(), "serif".into(), "monospace".into()]);
        names.sort_by_key(|s| s.to_lowercase());
        names.dedup();
        names
    });
    let id = ui.id().with("font-query");
    let mut query = ui
        .ctx()
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_default();
    let response = egui::ComboBox::from_id_salt("font-family")
        .icon(ovenling_ui::chevron)
        .width(ui.available_width())
        .truncate()
        .selected_text(family.as_str())
        .show_ui(ui, |ui| {
            ui.add(ovenling_ui::text(&mut query, "Search fonts…"));
            egui::ScrollArea::vertical()
                .max_height(240.)
                .show(ui, |ui| {
                    let needle = query.to_lowercase();
                    for name in names
                        .iter()
                        .filter(|name| name.to_lowercase().contains(&needle))
                    {
                        if ui
                            .selectable_label(family.as_str() == name.as_str(), name)
                            .clicked()
                        {
                            *family = name.clone();
                            query.clear();
                            ui.close();
                        }
                    }
                    if !query.trim().is_empty()
                        && !names
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(query.trim()))
                        && ui.button(format!("Use {}", query.trim())).clicked()
                    {
                        *family = query.trim().into();
                        query.clear();
                        ui.close();
                    }
                });
        });
    ui.ctx()
        .accesskit_node_builder(response.response.id, |node| node.set_label("Font family"));
    ovenling_ui::focus_ring(ui, &response.response);
    crate::test_geometry::record(ui.ctx(), "Font family", response.response.rect);
    ui.ctx().data_mut(|d| d.insert_temp(id, query));
}

/// Optional values are presented with their real effective fallback, but only
/// fields the user changes are materialized in the configuration tree.
pub fn complete(table: &Map<String, Value>, section: &str, timeout: i64) -> Map<String, Value> {
    let mut values = table.clone();
    if section == "pantry" {
        values
            .entry("shelf".to_owned())
            .or_insert(Value::String(String::new()));
    }
    if section.ends_with("arrow") {
        for (end, start) in [
            ("end_color", "color"),
            ("end_opacity", "opacity"),
            ("end_head_size", "head_size"),
        ] {
            if !values.contains_key(end)
                && let Some(value) = table.get(start)
            {
                values.insert(end.into(), value.clone());
            }
        }
    }
    if section == "notifications.copy" || section == "notifications.save" {
        let copy = section.ends_with("copy");
        for (key, value) in [
            ("enabled", Value::Boolean(true)),
            ("timeout_ms", Value::Integer(timeout)),
            (
                "title",
                Value::String(if copy { "Image copied" } else { "Image saved" }.into()),
            ),
            (
                "body",
                Value::String(
                    if copy {
                        "The image was copied to the clipboard."
                    } else {
                        "The image was saved successfully."
                    }
                    .into(),
                ),
            ),
        ] {
            values.entry(key.to_owned()).or_insert(value);
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_pin_controls_show_the_external_application_and_keep_pantry_labels() {
        let ctx = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(cookie_cutter_core::Config::default()).unwrap();
        for section in ["rolling_pin", "pantry"] {
            for _ in 0..3 {
                numeric_frame(
                    &ctx,
                    values[section].as_table_mut().unwrap(),
                    section,
                    &["enable", "command"],
                    vec![],
                );
            }
            let prefix = if section == "rolling_pin" {
                "Rolling Pin"
            } else {
                "Pantry"
            };
            let geometry = geometry(&ctx);
            assert!(geometry.contains_key(&format!("Enable {prefix} integration")));
            assert!(geometry.contains_key(&format!("{prefix} executable")));
        }
    }

    fn numeric_frame(
        ctx: &egui::Context,
        table: &mut Map<String, Value>,
        section: &str,
        keys: &[&str],
        events: Vec<egui::Event>,
    ) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600., 600.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    section_controls(ui, table, section, keys);
                });
            },
        );
    }

    #[test]
    fn shape_sides_step_in_whole_numbers() {
        let ctx = crate::ui_fonts::settings_context();
        let mut table = Value::try_from(cookie_cutter_core::config::ShapeToolConfig::default())
            .unwrap()
            .as_table()
            .unwrap()
            .clone();
        table.insert("shape".into(), Value::String("star".into()));
        for _ in 0..3 {
            numeric_frame(&ctx, &mut table, "tools.rectangle", &["sides"], vec![]);
        }
        let rect = geometry(&ctx)["Increase Points / sides"];
        let point = egui::pos2((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
        for pressed in [true, false] {
            numeric_frame(
                &ctx,
                &mut table,
                "tools.rectangle",
                &["sides"],
                click_events(point, pressed),
            );
        }
        assert_eq!(table["sides"].as_float(), Some(6.));
    }

    fn rectangle_frame(
        ctx: &egui::Context,
        values: &mut Value,
        section: &str,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700., 1000.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                let mut table = &mut *values;
                for part in section.split('.') {
                    table = table.get_mut(part).unwrap();
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    tool_controls(ui, table.as_table_mut().unwrap(), section, "rectangle");
                });
            },
        )
    }

    fn geometry(ctx: &egui::Context) -> std::collections::BTreeMap<String, [f32; 4]> {
        ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap())
    }

    fn click_events(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn field_frame(
        ctx: &egui::Context,
        table: &mut Map<String, Value>,
        section: &str,
        keys: &[&str],
        width: f32,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 1000.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                crate::test_geometry::begin_pass(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    section_controls(ui, table, section, keys);
                });
            },
        )
    }

    #[test]
    fn checkbox_labels_align_and_toggle_in_every_settings_section() {
        let defaults = Value::try_from(cookie_cutter_core::Config::default()).unwrap();
        for section in [
            "capture",
            "editor",
            "save",
            "notifications",
            "notifications.copy",
            "notifications.save",
        ] {
            let mut config = &defaults;
            for part in section.split('.') {
                config = &config[part];
            }
            let filled = complete(config.as_table().unwrap(), section, 3000);
            for (key, value) in filled.iter().filter(|(_, value)| value.is_bool()) {
                for width in [320., 600., 1080.] {
                    let ctx = crate::ui_fonts::settings_context();
                    let mut table = filled.clone();
                    field_frame(&ctx, &mut table, section, &[key], width, vec![]);
                    let bounds = geometry(&ctx);
                    let title = label(key);
                    let checkbox = bounds[&title];
                    let caption = bounds[&format!("{title} label")];
                    assert!(
                        checkbox[2] < caption[0],
                        "{section}.{key}: checkbox must precede its label"
                    );
                    assert!(
                        ((checkbox[1] + checkbox[3]) - (caption[1] + caption[3])).abs() < 1.,
                        "{section}.{key}: label must be vertically centered"
                    );
                    let point = egui::pos2(
                        (caption[0] + caption[2]) / 2.,
                        (caption[1] + caption[3]) / 2.,
                    );
                    for pressed in [true, false] {
                        field_frame(
                            &ctx,
                            &mut table,
                            section,
                            &[key],
                            width,
                            click_events(point, pressed),
                        );
                    }
                    assert_eq!(
                        table[key].as_bool(),
                        Some(!value.as_bool().unwrap()),
                        "{section}.{key}: clicking the label must toggle the setting"
                    );
                }
            }
        }
    }

    #[test]
    fn outline_palette_action_hit_targets_are_centered_in_the_color_row() {
        let ctx = crate::ui_fonts::settings_context();
        ctx.style_mut(|style| style.spacing.interact_size.y = 40.);
        let mut table = Map::from_iter([(
            "region_colors".into(),
            Value::Array(vec![Value::String("#ffffff".into())]),
        )]);
        field_frame(&ctx, &mut table, "editor", &["region_colors"], 340., vec![]);
        let bounds = geometry(&ctx);
        let color = bounds["Region color 1"];
        for name in [
            "Move Region color 1 up",
            "Move Region color 1 down",
            "Remove Region color 1",
        ] {
            let action = bounds[name];
            assert!(
                ((action[1] + action[3]) - (color[1] + color[3])).abs() < 1.,
                "{name}: the clickable area must be centered with the color picker"
            );
        }
    }

    #[test]
    fn outline_palettes_reorder_add_remove_and_allow_a_hidden_border() {
        let ctx = crate::ui_fonts::settings_context();
        let mut table = Map::from_iter([
            (
                "region_colors".into(),
                Value::Array(vec![
                    Value::String("#ff000080".into()),
                    Value::String("#00ff00".into()),
                ]),
            ),
            (
                "selection_colors".into(),
                Value::Array(vec![Value::String("#0000ff".into())]),
            ),
        ]);
        let selection = table["selection_colors"].clone();
        let keys = ["region_colors", "selection_colors"];
        field_frame(&ctx, &mut table, "editor", &keys, 340., vec![]);
        for (action, expected) in [
            ("Move Region color 1 up", vec!["#ff000080", "#00ff00"]),
            ("Move Region color 1 down", vec!["#00ff00", "#ff000080"]),
            ("Move Region color 2 down", vec!["#00ff00", "#ff000080"]),
            ("Move Region color 2 up", vec!["#ff000080", "#00ff00"]),
            ("Add Region color", vec!["#ff000080", "#00ff00", "#ffffff"]),
            ("Remove Region color 2", vec!["#ff000080", "#ffffff"]),
            ("Remove Region color 1", vec!["#ffffff"]),
            ("Remove Region color 1", vec![]),
            ("Add Region color", vec!["#ffffff"]),
        ] {
            let rect = geometry(&ctx)[action];
            let point = egui::pos2((rect[0] + rect[2]) / 2., (rect[1] + rect[3]) / 2.);
            for pressed in [true, false] {
                field_frame(
                    &ctx,
                    &mut table,
                    "editor",
                    &keys,
                    340.,
                    click_events(point, pressed),
                );
            }
            field_frame(&ctx, &mut table, "editor", &keys, 340., vec![]);
            let actual: Vec<_> = table["region_colors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|color| color.as_str().unwrap())
                .collect();
            assert_eq!(actual, expected, "{action}");
            assert_eq!(
                table["selection_colors"], selection,
                "region actions must preserve the selection palette"
            );
        }
    }

    #[test]
    fn rectangle_default_shape_is_editable_for_default_and_numbered_profiles() {
        for section in ["tools.rectangle", "profiles.2.rectangle"] {
            let ctx = crate::ui_fonts::settings_context();
            let mut values = Value::try_from(cookie_cutter_core::Config::default()).unwrap();
            let mut expected = values.clone();
            let parts: Vec<_> = section.split('.').collect();
            let mut table = &mut values;
            for part in &parts {
                table = table.get_mut(*part).unwrap();
            }
            table["shape"] = Value::String("heart".into());
            let before = values.clone();
            for _ in 0..2 {
                rectangle_frame(&ctx, &mut values, section, vec![]);
            }
            assert_eq!(values, before, "{section} changed while browsing");
            let controls = geometry(&ctx);
            assert!(controls.contains_key("Default shape"), "{section}");
            assert!(!controls.contains_key("Points / sides"), "{section}");
            assert!(controls.contains_key("Corner radius"), "{section}");
            let [left, top, right, bottom] = controls["Default shape"];
            let selector = egui::pos2((left + right) / 2., (top + bottom) / 2.);
            for pressed in [true, false] {
                rectangle_frame(&ctx, &mut values, section, click_events(selector, pressed));
            }
            let output = rectangle_frame(&ctx, &mut values, section, vec![]);
            let star = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Star" => {
                        Some(egui::Rect::from_min_size(text.pos, text.galley.size()).center())
                    }
                    _ => None,
                })
                .expect("Default shape menu must offer Star");
            for pressed in [true, false] {
                rectangle_frame(&ctx, &mut values, section, click_events(star, pressed));
            }
            let mut expected_table = &mut expected;
            for part in &parts {
                expected_table = expected_table.get_mut(*part).unwrap();
            }
            expected_table["shape"] = Value::String("star".into());
            assert_eq!(values, expected, "{section} edited the wrong settings");
            let controls = geometry(&ctx);
            assert!(!controls.contains_key("Points / sides"), "{section}");
            assert!(controls.contains_key("Corner radius"), "{section}");
        }
    }

    fn form_geometry(section: &str, shape: &str) -> std::collections::BTreeMap<String, [f32; 4]> {
        let ctx = crate::ui_fonts::settings_context();
        let mut table = Value::try_from(cookie_cutter_core::config::ShapeToolConfig::default())
            .unwrap()
            .as_table()
            .unwrap()
            .clone();
        table.insert("shape".into(), Value::String(shape.into()));
        for _ in 0..2 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700., 1000.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        controls(ui, &mut table, section);
                    });
                },
            );
        }
        ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap())
    }

    #[test]
    fn shape_controls_only_show_parameters_used_by_the_shape() {
        let rectangle = form_geometry("tools.rectangle", "rectangle");
        assert!(!rectangle.contains_key("Points / sides"));
        assert!(rectangle.contains_key("Corner radius"));
        let ellipse = form_geometry("tools.ellipse", "star");
        assert!(!ellipse.contains_key("Default shape"));
        assert!(!ellipse.contains_key("Points / sides"));
        assert!(!ellipse.contains_key("Corner radius"));
        let star = form_geometry("tools.rectangle", "star");
        assert!(star.contains_key("Points / sides"));
        assert!(!star.contains_key("Corner radius"));
    }

    #[test]
    fn browsing_shape_aliases_uses_their_controls_without_changing_shared_defaults() {
        for (selected, sides, corners) in [
            ("rectangle", false, true),
            ("star", true, false),
            ("polygon", true, false),
            ("triangle", false, false),
            ("heart", false, false),
            ("diamond", false, false),
            ("hexagon", false, false),
        ] {
            let ctx = crate::ui_fonts::settings_context();
            let mut table = Value::try_from(cookie_cutter_core::config::ShapeToolConfig::default())
                .unwrap()
                .as_table()
                .unwrap()
                .clone();
            table.insert("shape".into(), Value::String("heart".into()));
            let before = table.clone();
            let section = format!("tools.{}", tool_section(selected).unwrap());
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700., 1000.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    crate::test_geometry::begin_pass(ctx);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        tool_controls(ui, &mut table, &section, selected);
                    });
                },
            );
            let geometry: std::collections::BTreeMap<String, [f32; 4]> =
                ctx.data(|data| data.get_temp(egui::Id::new("test-geometry")).unwrap());
            assert_eq!(table, before, "{selected} changed shared defaults");
            assert_eq!(
                geometry.contains_key("Default shape"),
                selected == "rectangle",
                "{selected}"
            );
            assert_eq!(geometry.contains_key("Points / sides"), sides, "{selected}");
            assert_eq!(
                geometry.contains_key("Corner radius"),
                corners,
                "{selected}"
            );
        }
    }
}
