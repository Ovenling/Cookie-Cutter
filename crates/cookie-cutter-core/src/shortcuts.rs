//! Shared in-editor shortcut configuration and context-aware matching.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use serde::{Deserialize, Serialize};

macro_rules! actions {
    ($($action:ident => ($id:literal, $label:literal, $group:literal, $contexts:literal, [$($key:literal),*])),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ShortcutAction { $($action,)+ }

        pub const ACTIONS: &[ShortcutAction] = &[$(ShortcutAction::$action,)+];

        impl ShortcutAction {
            pub const fn id(self) -> &'static str { match self { $(Self::$action => $id,)+ } }
            pub const fn label(self) -> &'static str { match self { $(Self::$action => $label,)+ } }
            pub const fn group(self) -> &'static str { match self { $(Self::$action => $group,)+ } }
            const fn contexts(self) -> u8 { match self { $(Self::$action => $contexts,)+ } }
            fn defaults(self) -> Vec<KeyChord> {
                let keys: &[&str] = match self { $(Self::$action => &[$($key),*],)+ };
                keys.iter().map(|key| key.parse().expect("valid built-in shortcut")).collect()
            }
        }
    };
}

// Context bits: canvas = 1, QR scanner = 2, shared tool/export actions = 3.
actions! {
    Region => ("region", "Region", "Tools", 3, ["R"]),
    Select => ("select", "Select", "Tools", 3, ["V"]),
    Qr => ("qr", "QR scanner", "Tools", 3, ["Q"]),
    Pencil => ("pencil", "Pencil", "Tools", 3, ["P"]),
    Brush => ("brush", "Brush", "Tools", 3, ["B"]),
    Rectangle => ("rectangle", "Rectangle", "Shapes", 3, ["U"]),
    Ellipse => ("ellipse", "Ellipse", "Shapes", 3, ["O"]),
    Star => ("star", "Star", "Shapes", 3, ["Shift+S"]),
    Heart => ("heart", "Heart", "Shapes", 3, ["Shift+H"]),
    Polygon => ("polygon", "Polygon", "Shapes", 3, ["N"]),
    Triangle => ("triangle", "Triangle", "Shapes", 3, ["Shift+T"]),
    Diamond => ("diamond", "Diamond", "Shapes", 3, ["D"]),
    Hexagon => ("hexagon", "Hexagon", "Shapes", 3, ["G"]),
    Arrow => ("arrow", "Arrow", "Tools", 3, ["A"]),
    Step => ("step", "Step", "Tools", 3, ["S"]),
    Text => ("text", "Text", "Tools", 3, ["T"]),
    Highlight => ("highlight", "Highlight", "Tools", 3, ["I"]),
    BlurHighlight => ("blur_highlight", "Blur Highlight", "Tools", 3, ["K"]),
    Blur => ("blur", "Blur", "Tools", 3, ["L"]),
    Pixelate => ("pixelate", "Pixelate", "Tools", 3, ["X"]),
    SmartCensor => ("smart_censor", "Smart Censor", "Tools", 3, ["C"]),
    StrongBlur => ("strong_blur", "Strong blur", "Tools", 3, ["H"]),
    StrongPixelate => ("strong_pixelate", "Strong pixelate", "Tools", 3, ["J"]),
    Eraser => ("eraser", "Eraser", "Tools", 3, ["E"]),
    Copy => ("copy", "Copy screenshot", "Actions", 3, ["Enter", "Ctrl+Enter"]),
    Save => ("save", "Save screenshot", "Actions", 3, ["Ctrl+S"]),
    SaveAs => ("save_as", "Save as…", "Actions", 3, ["Ctrl+Shift+S"]),
    Pin => ("pin", "Pin screenshot", "Actions", 3, ["Ctrl+P"]),
    Close => ("close", "Close editor", "Actions", 1, ["Esc"]),
    CopySelection => ("copy_selection", "Copy selection", "Editing", 1, ["Ctrl+C"]),
    Paste => ("paste", "Paste", "Editing", 1, ["Ctrl+V"]),
    Cut => ("cut", "Cut", "Editing", 1, ["Ctrl+X"]),
    Duplicate => ("duplicate", "Duplicate", "Editing", 1, ["Ctrl+D"]),
    SelectAll => ("select_all", "Select all", "Editing", 1, ["Ctrl+A"]),
    InvertSelection => ("invert_selection", "Invert selection", "Editing", 1, ["Ctrl+I"]),
    Delete => ("delete", "Delete selection", "Editing", 1, ["Delete", "Backspace"]),
    Undo => ("undo", "Undo", "Editing", 3, ["Ctrl+Z"]),
    Redo => ("redo", "Redo", "Editing", 3, ["Ctrl+Shift+Z", "Ctrl+Y"]),
    MoveLeft => ("move_left", "Move left (1 px)", "Move selection", 1, ["Left"]),
    MoveRight => ("move_right", "Move right (1 px)", "Move selection", 1, ["Right"]),
    MoveUp => ("move_up", "Move up (1 px)", "Move selection", 1, ["Up"]),
    MoveDown => ("move_down", "Move down (1 px)", "Move selection", 1, ["Down"]),
    MoveLeftFast => ("move_left_fast", "Move left (10 px)", "Move selection", 1, ["Shift+Left"]),
    MoveRightFast => ("move_right_fast", "Move right (10 px)", "Move selection", 1, ["Shift+Right"]),
    MoveUpFast => ("move_up_fast", "Move up (10 px)", "Move selection", 1, ["Shift+Up"]),
    MoveDownFast => ("move_down_fast", "Move down (10 px)", "Move selection", 1, ["Shift+Down"]),
    MoveLeftFaster => ("move_left_faster", "Move left (100 px)", "Move selection", 1, ["Ctrl+Left"]),
    MoveRightFaster => ("move_right_faster", "Move right (100 px)", "Move selection", 1, ["Ctrl+Right"]),
    MoveUpFaster => ("move_up_faster", "Move up (100 px)", "Move selection", 1, ["Ctrl+Up"]),
    MoveDownFaster => ("move_down_faster", "Move down (100 px)", "Move selection", 1, ["Ctrl+Down"]),
    Profile0 => ("profile0", "Default profile", "Profiles", 1, ["0", "Backtick"]),
    Profile1 => ("profile1", "Profile 1", "Profiles", 1, ["1"]),
    Profile2 => ("profile2", "Profile 2", "Profiles", 1, ["2"]),
    Profile3 => ("profile3", "Profile 3", "Profiles", 1, ["3"]),
    Profile4 => ("profile4", "Profile 4", "Profiles", 1, ["4"]),
    Profile5 => ("profile5", "Profile 5", "Profiles", 1, ["5"]),
    Profile6 => ("profile6", "Profile 6", "Profiles", 1, ["6"]),
    Profile7 => ("profile7", "Profile 7", "Profiles", 1, ["7"]),
    Profile8 => ("profile8", "Profile 8", "Profiles", 1, ["8"]),
    Profile9 => ("profile9", "Profile 9", "Profiles", 1, ["9"]),
    QrPrevious => ("qr_previous", "Previous QR result", "QR controls", 2, ["Left"]),
    QrNext => ("qr_next", "Next QR result", "QR controls", 2, ["Right"]),
    QrExit => ("qr_exit", "Exit QR scanner", "QR controls", 2, ["Esc"]),
}

pub use ovenling_hotkeys::KeyChord;

/// Only explicit overrides are serialized; an empty list unbinds an action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShortcutBindings(pub BTreeMap<ShortcutAction, Vec<KeyChord>>);

impl ShortcutBindings {
    /// Filter a runtime copy without overwriting the saved integration binding.
    #[must_use]
    pub fn with_pin_enabled(mut self, enabled: bool) -> Self {
        if !enabled {
            self.set(ShortcutAction::Pin, Vec::new());
        }
        self
    }

    pub fn effective(&self, action: ShortcutAction) -> Vec<KeyChord> {
        self.bindings(action).to_vec()
    }

    pub fn set(&mut self, action: ShortcutAction, bindings: Vec<KeyChord>) {
        self.0.insert(action, bindings);
    }

    pub fn validate(&self) -> Result<(), String> {
        for &action in ACTIONS {
            let bindings = self.bindings(action);
            let mut seen = BTreeSet::new();
            for binding in bindings {
                let chord = binding
                    .normalized()
                    .ok_or_else(|| format!("{} needs a non-modifier key", action.id()))?;
                if !seen.insert(chord) {
                    return Err(format!("duplicate shortcut {binding} for {}", action.id()));
                }
            }
            if let Some(other) = self.conflicts(action, bindings).first()
                && let Some(binding) = bindings.iter().find(|binding| {
                    self.bindings(*other)
                        .iter()
                        .any(|other| binding.normalized() == other.normalized())
                })
            {
                return Err(format!(
                    "shortcut {binding} is assigned to both {} and {}",
                    action.id(),
                    other.id()
                ));
            }
        }
        Ok(())
    }

    pub fn resolve(&self, chord: &KeyChord, qr: bool) -> Option<ShortcutAction> {
        let event = chord.normalized()?;
        let context = if qr { 2 } else { 1 };
        ACTIONS.iter().copied().find(|action| {
            action.contexts() & context != 0
                && self
                    .bindings(*action)
                    .iter()
                    .any(|binding| binding.normalized().as_ref() == Some(&event))
        })
    }

    pub fn conflicts(&self, action: ShortcutAction, bindings: &[KeyChord]) -> Vec<ShortcutAction> {
        ACTIONS
            .iter()
            .copied()
            .filter(|other| {
                *other != action
                    && action.contexts() & other.contexts() != 0
                    && bindings.iter().any(|binding| {
                        binding.normalized().is_some_and(|binding| {
                            self.bindings(*other)
                                .iter()
                                .any(|other| other.normalized().as_ref() == Some(&binding))
                        })
                    })
            })
            .collect()
    }

    fn bindings(&self, action: ShortcutAction) -> &[KeyChord] {
        static DEFAULTS: OnceLock<BTreeMap<ShortcutAction, Vec<KeyChord>>> = OnceLock::new();
        self.0.get(&action).unwrap_or_else(|| {
            &DEFAULTS.get_or_init(|| {
                ACTIONS
                    .iter()
                    .map(|&action| (action, action.defaults()))
                    .collect()
            })[&action]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_resolution_covers_commands_tools_profiles_and_qr_context() {
        let bindings = ShortcutBindings::default();
        bindings.validate().unwrap();
        for (keysym, ctrl, shift, qr, expected) in [
            (0xff0d, false, false, false, ShortcutAction::Copy),
            (0xff8d, true, false, false, ShortcutAction::Copy),
            (u32::from('s'), true, false, false, ShortcutAction::Save),
            (u32::from('S'), true, true, false, ShortcutAction::SaveAs),
            (u32::from('s'), false, false, false, ShortcutAction::Step),
            (u32::from('S'), false, true, false, ShortcutAction::Star),
            (0xff51, false, false, false, ShortcutAction::MoveLeft),
            (0xff51, false, true, false, ShortcutAction::MoveLeftFast),
            (0xff51, true, false, false, ShortcutAction::MoveLeftFaster),
            (0xff51, false, false, true, ShortcutAction::QrPrevious),
            (0xff1b, false, false, false, ShortcutAction::Close),
            (0xff1b, false, false, true, ShortcutAction::QrExit),
            (u32::from('z'), true, false, true, ShortcutAction::Undo),
            (u32::from('z'), true, true, true, ShortcutAction::Redo),
            (u32::from('y'), true, false, true, ShortcutAction::Redo),
            (0xffb7, false, false, false, ShortcutAction::Profile7),
            (0xff95, false, false, false, ShortcutAction::Profile7),
            (0x60, false, false, false, ShortcutAction::Profile0),
        ] {
            assert_eq!(
                bindings.resolve(
                    &KeyChord {
                        keysym,
                        ctrl,
                        alt: false,
                        shift,
                        super_key: false
                    },
                    qr
                ),
                Some(expected)
            );
        }
        assert_eq!(
            bindings.resolve(
                &KeyChord::from_keysym(0x37, false, false, false, false).unwrap(),
                true
            ),
            None
        );
        assert_eq!(
            bindings.resolve(
                &KeyChord::from_keysym(0xff51, false, false, true, false).unwrap(),
                true
            ),
            None
        );
        assert!(bindings.0.is_empty());
    }

    #[test]
    fn explicit_unbinding_and_rebinding_replace_inherited_defaults() {
        let mut bindings = ShortcutBindings::default();
        bindings.set(ShortcutAction::Save, vec![]);
        bindings.set(ShortcutAction::Pencil, vec!["Ctrl+Alt+F2".parse().unwrap()]);
        bindings.validate().unwrap();
        assert_eq!(
            bindings.resolve(
                &KeyChord::from_keysym(u32::from('s'), true, false, false, false).unwrap(),
                false
            ),
            None
        );
        assert_eq!(
            bindings.resolve(
                &KeyChord::from_keysym(u32::from('p'), false, false, false, false).unwrap(),
                false
            ),
            None
        );
        assert_eq!(
            bindings.resolve(
                &KeyChord::from_keysym(0xffbf, true, true, false, false).unwrap(),
                false
            ),
            Some(ShortcutAction::Pencil)
        );
        assert!(bindings.effective(ShortcutAction::Save).is_empty());
        assert_eq!(
            bindings.effective(ShortcutAction::Undo)[0].to_string(),
            "Ctrl+Z"
        );
        assert_eq!(bindings.0.len(), 2);
    }

    #[test]
    fn collisions_include_defaults_and_tools_but_respect_exclusive_contexts() {
        let mut bindings = ShortcutBindings::default();
        assert_eq!(
            bindings.conflicts(ShortcutAction::Pencil, &["Ctrl+S".parse().unwrap()]),
            vec![ShortcutAction::Save]
        );
        assert_eq!(
            bindings.conflicts(ShortcutAction::QrExit, &["Esc".parse().unwrap()]),
            Vec::<ShortcutAction>::new()
        );
        bindings.set(ShortcutAction::QrPrevious, vec!["Ctrl+C".parse().unwrap()]);
        bindings.validate().unwrap();
        bindings.set(ShortcutAction::Pencil, vec!["Esc".parse().unwrap()]);
        let conflicts = bindings.conflicts(ShortcutAction::Pencil, &["Esc".parse().unwrap()]);
        assert_eq!(
            conflicts,
            vec![ShortcutAction::Close, ShortcutAction::QrExit]
        );
        assert!(bindings.validate().unwrap_err().contains("Esc"));
    }

    #[test]
    fn duplicate_aliases_and_invalid_programmatic_chords_are_rejected() {
        let mut bindings = ShortcutBindings::default();
        bindings.set(
            ShortcutAction::Copy,
            vec!["Enter".parse().unwrap(), "KP_Enter".parse().unwrap()],
        );
        assert!(bindings.validate().unwrap_err().contains("duplicate"));
        bindings.set(
            ShortcutAction::Copy,
            vec![KeyChord {
                keysym: 0xffe1,
                ctrl: false,
                alt: false,
                shift: false,
                super_key: false,
            }],
        );
        assert!(bindings.validate().is_err());
    }

    #[test]
    fn config_rejects_unknown_actions_bad_keys_duplicates_and_conflicts() {
        for source in [
            "[editor.shortcuts]\nnot_an_action = []",
            "[editor.shortcuts]\npencil = ['Ctrl+NotAKey']",
            "[editor.shortcuts]\ncopy = ['Enter', 'KP_Enter']",
            "[editor.shortcuts]\npencil = ['Ctrl+S']",
        ] {
            assert!(
                crate::Config::from_toml(source).is_err(),
                "accepted {source}"
            );
        }
    }

    #[test]
    fn action_ids_are_stable_serde_names_for_every_configurable_action() {
        let mut ids = BTreeSet::new();
        for &action in ACTIONS {
            assert!(ids.insert(action.id()));
            assert!(!action.label().is_empty());
            assert!(!action.group().is_empty());
            assert_eq!(serde_json::to_value(action).unwrap(), action.id());
        }
        assert_eq!(ids.len(), 63);
    }
}
