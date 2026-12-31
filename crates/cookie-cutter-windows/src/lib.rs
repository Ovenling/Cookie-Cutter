//! Windows GUI implementation shared by the editor and Settings processes.
//! The CLI and resident daemon link the configuration loader statically.
extern crate self as cookie_cutter_windows;

#[allow(dead_code)]
mod control;
mod editor;
use editor::Canvas;
mod gpu;
mod settings;

mod host;
pub use cookie_cutter_windows_config::{config, config_path, load_config};
use ovenling_crossplatform::painter;

use cookie_cutter_core::{
    Config, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation, InteractionModifiers,
    OutputSnapshot, Point, ToolKind,
};
use cookie_cutter_editor_protocol::{
    CanvasOutput, CanvasState, EditorAction as EditorFinalizeAction, EditorBootstrap,
    EditorCommand, EditorDirection,
};
use cookie_cutter_render::{CapturedOutput, Image};
use cookie_cutter_shared_memory::SharedPixels;

use egui::{Color32, Pos2, Rect, Vec2};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
#[cfg(test)]
use xkeysym::Keysym;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Bounds = cookie_cutter_core::Rect<GlobalLogical>;
const USE_UI_CANVAS: bool = true;

#[derive(Debug, thiserror::Error)]
enum EditorRuntimeError {
    #[error(transparent)]
    Interaction(#[from] cookie_cutter_core::CoreError),
}

#[allow(dead_code)]
#[path = "../../cookie-cutter-daemon/src/editor/shortcuts.rs"]
mod actions;
#[path = "../../cookie-cutter-editor/src/alignment.rs"]
mod alignment;
#[path = "../../cookie-cutter-editor/src/brush_cursor.rs"]
mod brush_cursor;
mod capture;
#[path = "../../cookie-cutter-editor/src/guides.rs"]
mod content;
#[allow(dead_code)]
#[path = "../../cookie-cutter-daemon/src/editor/controller.rs"]
mod controller;
mod delivery;
#[path = "../../cookie-cutter-editor/src/icons.rs"]
mod icons;
#[path = "../../cookie-cutter-editor/src/outline.rs"]
mod outline;
#[path = "../../cookie-cutter-editor/src/padding.rs"]
mod padding;
#[allow(dead_code)]
#[path = "../../cookie-cutter-editor/src/qr.rs"]
mod qr;
mod qr_open;
#[allow(dead_code)]
#[path = "../../cookie-cutter-editor/src/region_hover.rs"]
mod region_hover;
#[path = "../../cookie-cutter-editor/src/ribbon.rs"]
mod ribbon;
#[path = "../../cookie-cutter-editor/src/rotation_cursor.rs"]
mod rotation_cursor;
mod save_dialog;
mod sections;
#[path = "../../cookie-cutter-editor/src/shortcuts.rs"]
mod shortcuts;
#[path = "../../cookie-cutter-editor/src/test_geometry.rs"]
mod test_geometry;
#[path = "../../cookie-cutter-editor/src/tool_parameters.rs"]
mod tool_parameters;
#[allow(dead_code)]
#[path = "../../cookie-cutter-daemon/src/editor/toolbar.rs"]
mod toolbar;
#[allow(dead_code)]
#[path = "../../cookie-cutter-editor/src/ui.rs"]
mod ui;
#[allow(dead_code)]
#[path = "../../cookie-cutter-editor/src/ui_fonts.rs"]
mod ui_fonts;

struct SourceFrame {
    width: u32,
    height: u32,
    pixels: SharedPixels,
}

// The launchers and DLL exchange only process exit codes. Keep Rust values
// and their destructors on this side of the ABI boundary.
#[unsafe(no_mangle)]
pub extern "C" fn cookie_cutter_editor() -> i32 {
    match editor::run() {
        Ok(true) => 0,
        Ok(false) => 2,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn cookie_cutter_settings() -> i32 {
    match settings::run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}
