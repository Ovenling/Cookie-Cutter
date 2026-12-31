//! User-scoped Windows settings window with the shared editor controls and previews.

#[path = "../../cookie-cutter-editor/src/settings/chrome.rs"]
mod chrome;
#[path = "../../cookie-cutter-editor/src/settings/dialogs.rs"]
mod dialogs;
#[path = "../../cookie-cutter-editor/src/settings/fields.rs"]
mod fields;
#[path = "../../cookie-cutter-editor/src/settings/history.rs"]
mod history;
#[path = "../../cookie-cutter-editor/src/settings/model.rs"]
mod model;
#[path = "../../cookie-cutter-editor/src/settings/outlines.rs"]
mod outlines;
#[path = "../../cookie-cutter-editor/src/settings/pages.rs"]
mod pages;
#[path = "../../cookie-cutter-editor/src/settings/preview.rs"]
mod preview;
#[path = "../../cookie-cutter-editor/src/settings/shortcuts.rs"]
mod shortcuts;
#[path = "../../cookie-cutter-editor/src/settings/view.rs"]
mod view;
#[path = "../../cookie-cutter-editor/src/settings/widgets.rs"]
mod widgets;

use crate::{host, test_geometry, ui_fonts};
use std::time::Duration;
use winit::{
    keyboard::{Key, ModifiersState, NamedKey},
    platform::modifier_supplement::KeyEventExtModifierSupplement,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Settings {
    view: view::View,
}

impl Settings {
    fn new() -> Self {
        Self {
            view: view::View::new(),
        }
    }
}

impl host::Ui for Settings {
    fn record_key(&mut self, key: &winit::event::KeyEvent, modifiers: ModifiersState) -> bool {
        if !self.view.recording_global_shortcut() {
            return false;
        }
        let Some(symbol) = global_keysym(&key.key_without_modifiers()) else {
            return false;
        };
        self.view.capture_shortcut_key(
            symbol,
            egui::Modifiers {
                ctrl: modifiers.control_key(),
                alt: modifiers.alt_key(),
                shift: modifiers.shift_key(),
                mac_cmd: modifiers.super_key(),
                command: modifiers.control_key(),
            },
            key.state.is_pressed(),
            key.repeat,
        )
    }

    fn close_requested(&mut self) -> bool {
        self.view.request_close();
        self.view.exit
    }

    fn input(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // Capture shortcut assignments before egui handles apply, history and clipboard commands.
        let modifiers = input.modifiers;
        input.events.retain(|event| {
            let (key, modifiers, pressed, repeat) = match event {
                egui::Event::Key {
                    key,
                    modifiers,
                    pressed,
                    repeat,
                    ..
                } => (*key, *modifiers, *pressed, *repeat),
                egui::Event::Cut => (egui::Key::X, modifiers, true, false),
                egui::Event::Copy => (egui::Key::C, modifiers, true, false),
                egui::Event::Paste(_) => (egui::Key::V, modifiers, true, false),
                _ => return true,
            };
            !host::keysym(key).is_some_and(|symbol| {
                self.view
                    .capture_shortcut_key(symbol, modifiers, pressed, repeat)
            })
        });
    }

    fn draw(&mut self, ctx: &egui::Context, _gpu: Option<&mut crate::gpu::Gpu>) -> Result<()> {
        self.view.poll();
        test_geometry::begin_pass(ctx);
        self.view.show(ctx);
        test_geometry::report(ctx, "settings");
        if self.view.busy() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
        if self.view.exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        Ok(())
    }
}

fn global_keysym(key: &Key) -> Option<u32> {
    use cookie_cutter_core::shortcuts::KeyChord;
    let symbol = match key {
        Key::Named(NamedKey::PrintScreen) => 0xff61,
        Key::Named(NamedKey::ArrowDown) => 0xff54,
        Key::Named(NamedKey::ArrowUp) => 0xff52,
        Key::Named(NamedKey::ArrowLeft) => 0xff51,
        Key::Named(NamedKey::ArrowRight) => 0xff53,
        Key::Named(name) => format!("{name:?}").parse::<KeyChord>().ok()?.keysym,
        Key::Character(text) => text.parse::<KeyChord>().ok()?.keysym,
        _ => return None,
    };
    Some(symbol)
}

#[test]
fn shortcut_recorder_preserves_print_screen_and_function_keys() {
    assert_eq!(
        global_keysym(&Key::Named(NamedKey::PrintScreen)),
        Some(0xff61)
    );
    assert_eq!(global_keysym(&Key::Named(NamedKey::F16)), Some(0xffcd));
    assert_eq!(global_keysym(&Key::Named(NamedKey::Super)), None);
}

pub(super) fn run() -> Result<()> {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
    {
        Some("--help" | "-h") => println!("Configure Cookie Cutter in a native desktop window."),
        Some("--version") => println!("Cookie Cutter Settings {}", env!("CARGO_PKG_VERSION")),
        Some(_) => return Err("Usage: cookie-cutter-settings [--help | --version]".into()),
        None => host::run(
            "Cookie Cutter Settings",
            ui_fonts::settings_context(),
            Settings::new(),
            None,
        )?,
    }
    Ok(())
}
