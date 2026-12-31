//! Native text ownership, semantic shortcut routing, and configured hints.
use cookie_cutter_core::{
    ToolKind,
    config::ShapeKind,
    shortcuts::{ShortcutAction, ShortcutBindings},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolShortcut {
    Tool(ToolKind),
    Shape(ShapeKind),
}

pub fn tool(action: ShortcutAction) -> Option<ToolShortcut> {
    use ShortcutAction as A;
    Some(match action {
        A::Region => ToolShortcut::Tool(ToolKind::Region),
        A::Select => ToolShortcut::Tool(ToolKind::Pointer),
        A::Pencil => ToolShortcut::Tool(ToolKind::Pencil),
        A::Brush => ToolShortcut::Tool(ToolKind::Brush),
        A::Rectangle => ToolShortcut::Shape(ShapeKind::Rectangle),
        A::Ellipse => ToolShortcut::Tool(ToolKind::Ellipse),
        A::Star => ToolShortcut::Shape(ShapeKind::Star),
        A::Heart => ToolShortcut::Shape(ShapeKind::Heart),
        A::Polygon => ToolShortcut::Shape(ShapeKind::Polygon),
        A::Triangle => ToolShortcut::Shape(ShapeKind::Triangle),
        A::Diamond => ToolShortcut::Shape(ShapeKind::Diamond),
        A::Hexagon => ToolShortcut::Shape(ShapeKind::Hexagon),
        A::Arrow => ToolShortcut::Tool(ToolKind::Arrow),
        A::Step => ToolShortcut::Tool(ToolKind::Step),
        A::Text => ToolShortcut::Tool(ToolKind::Text),
        A::Highlight => ToolShortcut::Tool(ToolKind::Highlight),
        A::BlurHighlight => ToolShortcut::Tool(ToolKind::BlurHighlight),
        A::Blur => ToolShortcut::Tool(ToolKind::Blur),
        A::Pixelate => ToolShortcut::Tool(ToolKind::Pixelate),
        A::SmartCensor => ToolShortcut::Tool(ToolKind::SmartCensor),
        A::StrongBlur => ToolShortcut::Tool(ToolKind::StrongBlur),
        A::StrongPixelate => ToolShortcut::Tool(ToolKind::StrongPixelate),
        A::Eraser => ToolShortcut::Tool(ToolKind::Eraser),
        _ => return None,
    })
}

pub const PROFILES: [ShortcutAction; 10] = [
    ShortcutAction::Profile0,
    ShortcutAction::Profile1,
    ShortcutAction::Profile2,
    ShortcutAction::Profile3,
    ShortcutAction::Profile4,
    ShortcutAction::Profile5,
    ShortcutAction::Profile6,
    ShortcutAction::Profile7,
    ShortcutAction::Profile8,
    ShortcutAction::Profile9,
];

pub fn profile(action: ShortcutAction) -> Option<u8> {
    PROFILES
        .iter()
        .position(|&candidate| candidate == action)
        .map(|index| index as u8)
}

fn super_key(modifiers: egui::Modifiers) -> bool {
    // On Linux `command` mirrors Ctrl for egui text shortcuts; mac_cmd carries
    // the actual logo modifier supplied by the Wayland keyboard handler.
    modifiers.mac_cmd || (modifiers.command && !modifiers.ctrl)
}

fn typing_key(keysym: u32, modifiers: egui::Modifiers) -> bool {
    let keysym =
        cookie_cutter_core::shortcuts::KeyChord::from_keysym(keysym, false, false, false, false)
            .map_or(keysym, |chord| chord.keysym);
    !modifiers.ctrl
        && !modifiers.alt
        && !super_key(modifiers)
        && (matches!(keysym, 0xff0d | 0xff8d | 0xff09)
            || xkeysym::Keysym::new(keysym)
                .key_char()
                .is_some_and(|key| !key.is_control()))
}

fn native_text_key(keysym: u32, modifiers: egui::Modifiers) -> bool {
    // These belong to the focused field even when an export action is rebound
    // onto them. Check the chord, independently of the resolved editor action.
    matches!(keysym, 0xff08 | 0xffff | 0xff50..=0xff58 | 0xff63 | 0xff95..=0xff9f)
        || (modifiers.ctrl
            && !modifiers.alt
            && !super_key(modifiers)
            && matches!(
                keysym,
                0x41 | 0x43 | 0x56 | 0x58 | 0x59 | 0x5a | 0x61 | 0x63 | 0x76 | 0x78 | 0x79 | 0x7a
            ))
}

pub fn resolve(
    bindings: &ShortcutBindings,
    keysym: u32,
    modifiers: egui::Modifiers,
    text_focus: bool,
    qr: bool,
) -> Option<ShortcutAction> {
    let action = bindings.resolve(
        &cookie_cutter_core::shortcuts::KeyChord {
            keysym,
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            shift: modifiers.shift,
            super_key: super_key(modifiers),
        },
        qr,
    )?;
    if text_focus {
        // Native text fields own typing, caret movement, clipboard and history.
        // Export/close chords remain available while editing, including the
        // default Ctrl+Enter copy chord. Plain Return keeps multiline editing.
        if !matches!(
            action,
            ShortcutAction::Copy
                | ShortcutAction::Save
                | ShortcutAction::SaveAs
                | ShortcutAction::Pin
                | ShortcutAction::Close
        ) || typing_key(keysym, modifiers)
            || native_text_key(keysym, modifiers)
        {
            return None;
        }
    }
    Some(action)
}

pub fn repeats(action: ShortcutAction) -> bool {
    use ShortcutAction as A;
    matches!(
        action,
        A::Delete
            | A::MoveLeft
            | A::MoveRight
            | A::MoveUp
            | A::MoveDown
            | A::MoveLeftFast
            | A::MoveRightFast
            | A::MoveUpFast
            | A::MoveDownFast
            | A::MoveLeftFaster
            | A::MoveRightFaster
            | A::MoveUpFaster
            | A::MoveDownFaster
    )
}

pub fn hint(bindings: &ShortcutBindings, action: ShortcutAction, title: &str) -> String {
    let keys = bindings
        .effective(action)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    format!(
        "{title} · {}",
        if keys.is_empty() {
            "Unbound".into()
        } else {
            keys.join(" / ")
        }
    )
}

fn shape_action(shape: ShapeKind) -> ShortcutAction {
    match shape {
        ShapeKind::Rectangle => ShortcutAction::Rectangle,
        ShapeKind::Star => ShortcutAction::Star,
        ShapeKind::Heart => ShortcutAction::Heart,
        ShapeKind::Polygon => ShortcutAction::Polygon,
        ShapeKind::Triangle => ShortcutAction::Triangle,
        ShapeKind::Diamond => ShortcutAction::Diamond,
        ShapeKind::Hexagon => ShortcutAction::Hexagon,
    }
}

pub fn shape_hint(bindings: &ShortcutBindings, shape: ShapeKind) -> String {
    hint(bindings, shape_action(shape), shape.label())
}

pub fn tool_hint(bindings: &ShortcutBindings, tool: ToolKind, title: &str) -> String {
    let action = match tool {
        ToolKind::Region => ShortcutAction::Region,
        ToolKind::Pointer => ShortcutAction::Select,
        ToolKind::Pencil => ShortcutAction::Pencil,
        ToolKind::Brush => ShortcutAction::Brush,
        ToolKind::Rectangle => ShortcutAction::Rectangle,
        ToolKind::Ellipse => ShortcutAction::Ellipse,
        ToolKind::Arrow => ShortcutAction::Arrow,
        ToolKind::Step => ShortcutAction::Step,
        ToolKind::Text => ShortcutAction::Text,
        ToolKind::Highlight => ShortcutAction::Highlight,
        ToolKind::BlurHighlight => ShortcutAction::BlurHighlight,
        ToolKind::Blur => ShortcutAction::Blur,
        ToolKind::Pixelate => ShortcutAction::Pixelate,
        ToolKind::SmartCensor => ShortcutAction::SmartCensor,
        ToolKind::StrongBlur => ShortcutAction::StrongBlur,
        ToolKind::StrongPixelate => ShortcutAction::StrongPixelate,
        ToolKind::Eraser => ShortcutAction::Eraser,
    };
    let mut text = hint(bindings, action, title);
    if tool == ToolKind::Region {
        text.push_str("\nClick a section, window, or screen. Hold Alt for the whole window.");
    }
    text
}

pub fn action_hint(bindings: &ShortcutBindings, label: &str) -> String {
    let action = match label {
        "Copy" => ShortcutAction::Copy,
        "Save" => ShortcutAction::Save,
        "Pin" => ShortcutAction::Pin,
        "Save as..." => ShortcutAction::SaveAs,
        "Close" => ShortcutAction::Close,
        _ => return label.into(),
    };
    hint(bindings, action, action.label())
}

pub fn profile_hint(bindings: &ShortcutBindings) -> String {
    let mut lines: Vec<_> = PROFILES
        .into_iter()
        .map(|action| hint(bindings, action, action.label()))
        .collect();
    lines.push("Edits last until this capture closes".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_routing_covers_tools_shapes_profiles_actions_and_qr() {
        let mut bindings = ShortcutBindings::default();
        for (action, original, rebound) in [
            (ShortcutAction::Region, 'r' as u32, "F1"),
            (ShortcutAction::Star, 's' as u32, "F2"),
            (ShortcutAction::Profile1, '1' as u32, "F3"),
            (ShortcutAction::Qr, 'q' as u32, "F4"),
            (ShortcutAction::Copy, 0xff0d, "F5"),
        ] {
            let modifiers = if action == ShortcutAction::Star {
                egui::Modifiers::SHIFT
            } else {
                egui::Modifiers::NONE
            };
            assert_eq!(
                resolve(&bindings, original, modifiers, false, false),
                Some(action)
            );
            let chord = rebound
                .parse::<cookie_cutter_core::shortcuts::KeyChord>()
                .unwrap();
            bindings.set(action, vec![chord.clone()]);
            assert_eq!(resolve(&bindings, original, modifiers, false, false), None);
            assert_eq!(
                resolve(&bindings, chord.keysym, egui::Modifiers::NONE, false, false),
                Some(action)
            );
            bindings.set(action, vec![]);
            assert_eq!(
                resolve(&bindings, chord.keysym, egui::Modifiers::NONE, false, false),
                None
            );
        }
        assert_eq!(
            resolve(&bindings, 0xff51, egui::Modifiers::NONE, false, false),
            Some(ShortcutAction::MoveLeft)
        );
        assert_eq!(
            resolve(&bindings, 0xff51, egui::Modifiers::NONE, false, true),
            Some(ShortcutAction::QrPrevious)
        );
        assert_eq!(
            resolve(&bindings, 0xff1b, egui::Modifiers::NONE, false, true),
            Some(ShortcutAction::QrExit)
        );
        assert_eq!(
            resolve(&bindings, '2' as u32, egui::Modifiers::NONE, false, true),
            None
        );
    }

    #[test]
    fn native_text_owns_plain_letters_return_and_editing_chords() {
        let mut bindings = ShortcutBindings::default();
        for (key, modifiers) in [
            ('r' as u32, egui::Modifiers::NONE),
            ('1' as u32, egui::Modifiers::NONE),
            ('z' as u32, egui::Modifiers::CTRL),
            ('c' as u32, egui::Modifiers::CTRL),
            (0xff51, egui::Modifiers::NONE),
            (0xff0d, egui::Modifiers::NONE),
        ] {
            assert_eq!(resolve(&bindings, key, modifiers, true, false), None);
        }
        assert_eq!(
            resolve(&bindings, 0xff0d, egui::Modifiers::CTRL, true, false),
            Some(ShortcutAction::Copy)
        );
        bindings.set(ShortcutAction::Copy, vec!["W".parse().unwrap()]);
        assert_eq!(
            resolve(&bindings, 'w' as u32, egui::Modifiers::NONE, true, false),
            None
        );
        bindings.set(ShortcutAction::Region, vec!["Ctrl+R".parse().unwrap()]);
        assert_eq!(
            resolve(&bindings, 'r' as u32, egui::Modifiers::CTRL, true, false),
            None
        );
        bindings.set(ShortcutAction::Copy, vec!["€".parse().unwrap()]);
        assert_eq!(
            resolve(&bindings, 0x20ac, egui::Modifiers::NONE, true, false),
            None
        );
        bindings.set(ShortcutAction::Copy, vec!["F4".parse().unwrap()]);
        assert_eq!(
            resolve(&bindings, 0xffc1, egui::Modifiers::NONE, true, false),
            Some(ShortcutAction::Copy)
        );
    }

    #[test]
    fn rebinding_export_cannot_take_native_clipboard_caret_or_delete_keys() {
        for source in [
            "Ctrl+C",
            "Ctrl+V",
            "Ctrl+X",
            "Ctrl+A",
            "Ctrl+Z",
            "Ctrl+Shift+Z",
            "Ctrl+Y",
            "Delete",
            "Backspace",
            "Left",
            "Ctrl+Right",
            "Home",
            "Shift+End",
        ] {
            let mut bindings = ShortcutBindings::default();
            let chord: cookie_cutter_core::shortcuts::KeyChord = source.parse().unwrap();
            for owner in bindings.conflicts(ShortcutAction::Save, std::slice::from_ref(&chord)) {
                bindings.set(owner, vec![]);
            }
            bindings.set(ShortcutAction::Save, vec![chord.clone()]);
            let modifiers = egui::Modifiers {
                ctrl: chord.ctrl,
                alt: chord.alt,
                shift: chord.shift,
                mac_cmd: chord.super_key,
                command: chord.ctrl,
            };
            assert_eq!(
                resolve(&bindings, chord.keysym, modifiers, false, false),
                Some(ShortcutAction::Save),
                "{source}"
            );
            assert_eq!(
                resolve(&bindings, chord.keysym, modifiers, true, false),
                None,
                "{source}"
            );
        }
    }

    #[test]
    fn captured_legacy_layout_letters_never_steal_native_text_input() {
        let mut bindings = ShortcutBindings::default();
        let chord = cookie_cutter_core::shortcuts::KeyChord::from_keysym(
            0x06c6, false, false, false, false,
        )
        .unwrap();
        bindings.set(ShortcutAction::Save, vec![chord]);
        assert_eq!(
            resolve(&bindings, 0x06c6, egui::Modifiers::NONE, false, false),
            Some(ShortcutAction::Save)
        );
        assert_eq!(
            resolve(&bindings, 0x06c6, egui::Modifiers::NONE, true, false),
            None
        );
    }

    #[test]
    fn super_is_distinct_from_egui_control_command_alias() {
        let mut bindings = ShortcutBindings::default();
        bindings.set(ShortcutAction::Save, vec!["Super+F5".parse().unwrap()]);
        assert_eq!(
            resolve(
                &bindings,
                0xffc2,
                egui::Modifiers {
                    mac_cmd: true,
                    ..egui::Modifiers::NONE
                },
                false,
                false
            ),
            Some(ShortcutAction::Save)
        );
        assert_eq!(
            resolve(
                &bindings,
                0xffc2,
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..egui::Modifiers::NONE
                },
                false,
                false
            ),
            None
        );
    }

    #[test]
    fn hints_use_effective_bindings_and_identify_unbound_actions() {
        let mut bindings = ShortcutBindings::default();
        assert!(tool_hint(&bindings, ToolKind::Region, "Region").starts_with("Region · R\n"));
        bindings.set(ShortcutAction::Region, vec!["Ctrl+F1".parse().unwrap()]);
        assert!(tool_hint(&bindings, ToolKind::Region, "Region").starts_with("Region · Ctrl+F1\n"));
        bindings.set(ShortcutAction::Save, vec![]);
        assert_eq!(action_hint(&bindings, "Save"), "Save screenshot · Unbound");
        bindings.set(ShortcutAction::Heart, vec![]);
        assert_eq!(shape_hint(&bindings, ShapeKind::Heart), "Heart · Unbound");
        bindings.set(ShortcutAction::Profile1, vec!["F9".parse().unwrap()]);
        assert!(profile_hint(&bindings).contains("Profile 1 · F9"));
    }

    #[test]
    fn repeat_policy_follows_actions_after_rebinding() {
        let mut bindings = ShortcutBindings::default();
        bindings.set(ShortcutAction::MoveLeft, vec!["F1".parse().unwrap()]);
        bindings.set(ShortcutAction::Copy, vec!["Left".parse().unwrap()]);
        assert!(repeats(
            resolve(&bindings, 0xffbe, egui::Modifiers::NONE, false, false).unwrap()
        ));
        assert!(!repeats(
            resolve(&bindings, 0xff51, egui::Modifiers::NONE, false, false).unwrap()
        ));
        for action in cookie_cutter_core::shortcuts::ACTIONS {
            if tool(*action).is_some()
                || profile(*action).is_some()
                || matches!(
                    action,
                    ShortcutAction::Save
                        | ShortcutAction::SaveAs
                        | ShortcutAction::Pin
                        | ShortcutAction::Qr
                )
            {
                assert!(!repeats(*action));
            }
        }
    }
}
