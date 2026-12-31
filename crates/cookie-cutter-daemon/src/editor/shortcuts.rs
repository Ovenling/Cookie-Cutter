//! Semantic canvas commands, independent of whichever keys invoke them.

use cookie_cutter_core::{
    EditorKey, InteractionModifiers,
    shortcuts::{KeyChord, ShortcutAction, ShortcutBindings},
};

use super::{
    EditorFinalizeAction, EditorRuntimeError,
    controller::{ControllerAction, EditorController},
};

pub(super) fn chord(keysym: u32, modifiers: InteractionModifiers, super_key: bool) -> KeyChord {
    KeyChord {
        keysym,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        shift: modifiers.shift,
        super_key,
    }
}

pub(super) fn resolve_key(
    bindings: &ShortcutBindings,
    event: &KeyChord,
    repeated: bool,
    editing_text: bool,
    text_editor: bool,
) -> Option<ShortcutAction> {
    let action = bindings.resolve(event, false)?;
    if (repeated && !repeats(action))
        || (super::USE_UI_CANVAS && editing_text && !text_editor && action != ShortcutAction::Close)
    {
        return None;
    }
    Some(action)
}

pub(super) fn dispatch(
    controller: &mut EditorController,
    action: ShortcutAction,
) -> Result<ControllerAction, EditorRuntimeError> {
    match action {
        ShortcutAction::Copy => controller.finalize(EditorFinalizeAction::Copy),
        ShortcutAction::Save => controller.finalize(EditorFinalizeAction::Save),
        ShortcutAction::Pin => controller.finalize(EditorFinalizeAction::Pin),
        ShortcutAction::Close => controller.key_press(EditorKey::Escape),
        ShortcutAction::Undo => controller.undo(),
        ShortcutAction::Redo => controller.redo(),
        ShortcutAction::CopySelection => controller.copy_selected(),
        ShortcutAction::Paste => controller.paste(),
        ShortcutAction::Cut => controller.cut_selected(),
        ShortcutAction::Duplicate => controller.duplicate_selected(),
        ShortcutAction::SelectAll => controller.select_all_objects(),
        ShortcutAction::InvertSelection => controller.invert_object_selection(),
        ShortcutAction::Delete => controller.key_press(EditorKey::Delete),
        _ => {
            let Some((key, modifiers)) = movement(action) else {
                // Tool/profile/QR controls and Save As are owned by the native helper.
                return Ok(ControllerAction::None);
            };
            let previous = controller.modifiers();
            controller.set_modifiers(modifiers);
            let result = controller.key_press(key);
            controller.set_modifiers(previous);
            result
        }
    }
}

pub(super) fn repeats(action: ShortcutAction) -> bool {
    action == ShortcutAction::Delete || movement(action).is_some()
}

fn movement(action: ShortcutAction) -> Option<(EditorKey, InteractionModifiers)> {
    let (key, shift, control) = match action {
        ShortcutAction::MoveLeft => (EditorKey::ArrowLeft, false, false),
        ShortcutAction::MoveRight => (EditorKey::ArrowRight, false, false),
        ShortcutAction::MoveUp => (EditorKey::ArrowUp, false, false),
        ShortcutAction::MoveDown => (EditorKey::ArrowDown, false, false),
        ShortcutAction::MoveLeftFast => (EditorKey::ArrowLeft, true, false),
        ShortcutAction::MoveRightFast => (EditorKey::ArrowRight, true, false),
        ShortcutAction::MoveUpFast => (EditorKey::ArrowUp, true, false),
        ShortcutAction::MoveDownFast => (EditorKey::ArrowDown, true, false),
        ShortcutAction::MoveLeftFaster => (EditorKey::ArrowLeft, false, true),
        ShortcutAction::MoveRightFaster => (EditorKey::ArrowRight, false, true),
        ShortcutAction::MoveUpFaster => (EditorKey::ArrowUp, false, true),
        ShortcutAction::MoveDownFaster => (EditorKey::ArrowDown, false, true),
        _ => return None,
    };
    Some((
        key,
        InteractionModifiers {
            shift,
            control,
            alt: false,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::{InteractionModifiers, Point, config::Config};

    #[test]
    fn raw_keys_respect_unbinding_rebinding_and_native_text_ownership() {
        let mut bindings = ShortcutBindings::default();
        bindings.set(ShortcutAction::Close, vec!["F4".parse().unwrap()]);
        bindings.set(ShortcutAction::Delete, vec![]);
        assert_eq!(
            resolve_key(
                &bindings,
                &chord(0xffc1, InteractionModifiers::default(), false),
                false,
                true,
                false
            ),
            Some(ShortcutAction::Close)
        );
        for old in [0xff1b, 0xffff, 0xff08] {
            assert_eq!(
                resolve_key(
                    &bindings,
                    &chord(old, InteractionModifiers::default(), false),
                    false,
                    false,
                    false
                ),
                None
            );
        }
        let control = InteractionModifiers {
            control: true,
            ..InteractionModifiers::default()
        };
        assert_eq!(
            resolve_key(
                &bindings,
                &chord(u32::from('z'), control, false),
                false,
                true,
                false
            ),
            None
        );
        assert_eq!(
            resolve_key(
                &bindings,
                &chord(u32::from('z'), control, false),
                false,
                false,
                false
            ),
            Some(ShortcutAction::Undo)
        );
        assert_eq!(
            resolve_key(
                &bindings,
                &chord(u32::from('z'), control, false),
                true,
                false,
                false
            ),
            None
        );
        assert_eq!(
            resolve_key(
                &bindings,
                &chord(0xff51, InteractionModifiers::default(), false),
                true,
                false,
                false
            ),
            Some(ShortcutAction::MoveLeft)
        );
    }

    fn selected_region() -> EditorController {
        let mut config = Config::default();
        config.capture.select_all_screens_by_default = false;
        let mut controller = EditorController::new(&config).unwrap();
        controller.pointer_press(Point::new(20., 20.)).unwrap();
        controller.pointer_motion(Point::new(120., 120.)).unwrap();
        controller.pointer_release(Point::new(120., 120.)).unwrap();
        assert_eq!(controller.document().capture_regions.len(), 1);
        controller
    }

    #[test]
    fn movement_uses_action_distance_and_restores_physical_modifiers() {
        for (action, dx, dy) in [
            (ShortcutAction::MoveLeft, -1., 0.),
            (ShortcutAction::MoveRight, 1., 0.),
            (ShortcutAction::MoveUp, 0., -1.),
            (ShortcutAction::MoveDown, 0., 1.),
            (ShortcutAction::MoveLeftFast, -10., 0.),
            (ShortcutAction::MoveRightFast, 10., 0.),
            (ShortcutAction::MoveUpFast, 0., -10.),
            (ShortcutAction::MoveDownFast, 0., 10.),
            (ShortcutAction::MoveLeftFaster, -100., 0.),
            (ShortcutAction::MoveRightFaster, 100., 0.),
            (ShortcutAction::MoveUpFaster, 0., -100.),
            (ShortcutAction::MoveDownFaster, 0., 100.),
        ] {
            let mut controller = selected_region();
            let previous = controller.document().capture_regions[0].rect;
            let physical = InteractionModifiers {
                shift: true,
                control: true,
                alt: true,
            };
            controller.set_modifiers(physical);
            dispatch(&mut controller, action).unwrap();
            let current = controller.document().capture_regions[0].rect;
            assert_eq!(
                current.min,
                Point::new(previous.min.x + dx, previous.min.y + dy),
                "{action:?}"
            );
            assert_eq!(controller.modifiers(), physical);
        }
    }

    #[test]
    fn history_and_delete_remain_semantic_after_keys_are_unbound() {
        let mut controller = selected_region();
        dispatch(&mut controller, ShortcutAction::Delete).unwrap();
        assert!(controller.document().capture_regions.is_empty());
        dispatch(&mut controller, ShortcutAction::Undo).unwrap();
        assert_eq!(controller.document().capture_regions.len(), 1);
        dispatch(&mut controller, ShortcutAction::Redo).unwrap();
        assert!(controller.document().capture_regions.is_empty());
    }

    #[test]
    fn close_and_export_actions_use_the_existing_controller_graph() {
        use super::super::EditorFinalizeAction;
        for (action, expected) in [
            (ShortcutAction::Copy, EditorFinalizeAction::Copy),
            (ShortcutAction::Save, EditorFinalizeAction::Save),
            (ShortcutAction::Pin, EditorFinalizeAction::Pin),
        ] {
            assert_eq!(
                dispatch(&mut selected_region(), action).unwrap(),
                ControllerAction::Finalize(expected)
            );
        }
        assert_eq!(
            dispatch(&mut selected_region(), ShortcutAction::Close).unwrap(),
            ControllerAction::Cancel
        );
    }
}
