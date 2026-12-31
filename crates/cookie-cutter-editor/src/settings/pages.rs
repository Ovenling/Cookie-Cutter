//! Semantic groups for application settings, using the same form as tool defaults.
use super::{fields, widgets};
use toml::Value;

// Title, nested table (empty for the page itself), and ordered field names.
type Group = (&'static str, &'static str, &'static [&'static str]);

fn groups(section: &str) -> &'static [Group] {
    match section {
        "capture" => &[
            (
                "General",
                "",
                &[
                    #[cfg(not(windows))]
                    "preferred_backend",
                    "capture_timeout_ms",
                    "include_cursor",
                    "include_rolling_pin",
                ],
            ),
            (
                "Selection",
                "",
                &[
                    "dim_amount",
                    "select_all_screens_by_default",
                    "easy_window_selection",
                    "easy_window_section_selection",
                ],
            ),
        ],
        "editor" => &[
            (
                "Editing",
                "",
                &["toolbar_layout", "default_tool", "undo_limit"],
            ),
            (
                "Selection handles",
                "",
                &["handle_size", "hit_slop", "minimum_region_size"],
            ),
            (
                "Outlines",
                "",
                &[
                    "region_colors",
                    "selection_colors",
                    "selection_animation_speed",
                ],
            ),
            (
                "Target highlight",
                "",
                &[
                    "target_highlight_color",
                    "target_transition_ms",
                    "target_transition_easing",
                ],
            ),
            (
                "Toolbar actions",
                "",
                &[
                    "show_copy",
                    "show_save",
                    "show_save_as",
                    "show_pin",
                    "separate_region_actions",
                ],
            ),
            (
                "Region padding",
                "",
                &["padding_outline_color", "padding_background_color"],
            ),
        ],
        "save" => &[
            ("Files", "", &["directory", "filename", "create_directory"]),
            #[cfg(not(windows))]
            ("File storage", "", &["file_mode"]),
        ],
        "pantry" => &[("Integration", "", &["enable", "shelf", "command"])],
        "rolling_pin" => &[("Integration", "", &["enable", "command"])],
        "notifications" => &[
            ("General", "", &["enabled", "timeout_ms"]),
            (
                "When copying",
                "copy",
                &["enabled", "timeout_ms", "title", "body"],
            ),
            (
                "When saving",
                "save",
                &["enabled", "timeout_ms", "title", "body"],
            ),
        ],
        "limits" => &[
            (
                "Easy section selection",
                "",
                &[
                    "easy_section_selection_timeout_ms",
                    "maximum_easy_section_selection_sections",
                    "maximum_easy_section_selection_windows",
                ],
            ),
            (
                "Capture and export",
                "",
                &[
                    "maximum_capture_megapixels",
                    "maximum_export_megapixels",
                    "maximum_image_dimension",
                    "maximum_image_memory_mib",
                ],
            ),
            (
                "Annotations",
                "",
                &["maximum_scene_objects", "maximum_text_bytes"],
            ),
        ],
        _ => &[],
    }
}

pub fn show(ui: &mut egui::Ui, config: &mut Value, section: &str, timeout: i64) {
    let pin = config
        .get("rolling_pin")
        .and_then(|v| v.get("enable"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(values) = config.get_mut(section) else {
        return;
    };
    let groups = groups(section);
    if matches!(section, "pantry" | "rolling_pin") {
        ui.set_max_width(ui.available_width().min(660.));
    }
    // The master notification options precede the paired Copy/Save sections.
    if section == "notifications" {
        ui.scope(|ui| {
            if ui.available_width() >= 764. {
                ui.set_max_width((ui.available_width() - 46.) / 2.);
            }
            show_groups(ui, values, section, timeout, pin, &groups[..1]);
        });
        ui.add_space(22.);
        show_groups(ui, values, section, timeout, pin, &groups[1..]);
    } else {
        show_groups(ui, values, section, timeout, pin, groups);
    }
}

fn show_groups(
    ui: &mut egui::Ui,
    values: &mut Value,
    section: &str,
    timeout: i64,
    pin: bool,
    groups: &[Group],
) {
    let titles: Vec<_> = groups.iter().map(|(title, _, _)| *title).collect();
    widgets::groups(ui, &titles, "Settings section", |ui, index| {
        let (_, nested, keys) = groups[index];
        let description = match section {
            "pantry" => Some(
                "Add Send to Pantry actions for screenshots and QR results. Sending keeps the shelf's current visibility.",
            ),
            "rolling_pin" => Some(
                "Pin finished images with Rolling Pin. Install it separately and configure image appearance and controls in Rolling Pin's settings.",
            ),
            _ => None,
        };
        if let Some(text) = description {
            ui.label(text);
            ui.add_space(18.);
        }
        let value = if nested.is_empty() {
            &mut *values
        } else {
            &mut values[nested]
        };
        let Some(table) = value.as_table_mut() else {
            return;
        };
        let path = if nested.is_empty() {
            section.to_owned()
        } else {
            format!("{section}.{nested}")
        };
        let mut filled = fields::complete(table, &path, timeout);
        let before = filled.clone();
        let integration = matches!(section, "pantry" | "rolling_pin");
        let enabled = filled
            .get("enable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let visible: Vec<_> = keys
            .iter()
            .copied()
            .filter(|key| {
                #[cfg(target_os = "linux")]
                if *key == "preferred_backend" && ovenling_hotkeys::x11_session() {
                    return false;
                }
                (pin || !matches!(*key, "include_rolling_pin" | "show_pin"))
                    && (!integration || enabled || *key == "enable")
            })
            .collect();
        fields::section_controls(ui, &mut filled, &path, &visible);
        if section == "save" && keys.contains(&"filename") {
            ui.add_space(8.);
            ui.label("Filename example");
            let pattern = filled["filename"]
                .as_str()
                .unwrap_or("Screenshot_{date}_{time}.png");
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        pattern
                            .replace("{date}", "2026-10-15")
                            .replace("{time}", "12-34-56"),
                    )
                    .monospace(),
                )
                .wrap(),
            );
        }
        // Display effective optional values without writing them until edited.
        for (key, value) in filled {
            if before.get(&key) != Some(&value) {
                if section == "pantry" && key == "shelf" && value.as_str() == Some("") {
                    table.remove(&key);
                } else {
                    table.insert(key, value);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_cover_every_application_setting_once() {
        let config = Value::try_from(cookie_cutter_core::Config::default()).unwrap();
        for section in [
            "capture",
            "editor",
            "save",
            "notifications",
            "rolling_pin",
            "limits",
            "pantry",
        ] {
            let mut remaining = config[section].clone();
            for (_, nested, keys) in groups(section) {
                let table = if nested.is_empty() {
                    &mut remaining
                } else {
                    &mut remaining[*nested]
                };
                let path = if nested.is_empty() {
                    section.to_owned()
                } else {
                    format!("{section}.{nested}")
                };
                *table = Value::Table(fields::complete(table.as_table().unwrap(), &path, 3000));
                for key in *keys {
                    assert!(
                        table.as_table_mut().unwrap().remove(*key).is_some(),
                        "missing or duplicate {path}.{key}"
                    );
                }
            }
            let table = remaining.as_table_mut().unwrap();
            // The Windows host has a single capture backend and
            // inherits the destination ACL on save.
            #[cfg(windows)]
            for &key in match section {
                "capture" => &["preferred_backend"][..],
                "save" => &["file_mode"][..],
                _ => &[],
            } {
                assert!(table.remove(key).is_some(), "unexpected control for {key}");
            }
            // Tool visibility is configured on each Tools page.
            if section == "editor" {
                table.remove("disabled_tools");
                table.remove("step_counter_start");
                // In-editor key bindings have their own Shortcuts tab.
                table.remove("shortcuts");
            }
            table.retain(|_, value| !value.as_table().is_some_and(|table| table.is_empty()));
            assert!(
                table.is_empty(),
                "settings without controls in {section}: {table:?}"
            );
        }
    }
}
