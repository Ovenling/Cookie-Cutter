//! Private wire contract between the daemon-owned editor and its presentation helper.

#[cfg(unix)]
pub mod frame_transport;
#[cfg(unix)]
pub mod input;
pub mod scene_delta;
pub use scene_delta::{CanvasDelta, CanvasMetadata};

use cookie_cutter_core::{
    CaptureRegion, GlobalLogical, ObjectId, Point, Rect, RegionId, SceneObject, ToolKind,
    config::ToolDefaults,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Initial immutable display placement plus mutable tool defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorBootstrap {
    pub editor: cookie_cutter_core::config::EditorConfig,
    pub pantry: cookie_cutter_core::config::PantryConfig,
    pub rolling_pin: cookie_cutter_core::config::RollingPinConfig,
    /// Initial targets grouped by window, frontmost first, sections before their window.
    /// Empty for imports or unsupported compositors.
    pub region_targets: Vec<RegionTarget>,
    pub output_names: Vec<String>,
    pub canvas_outputs: Vec<CanvasOutput>,
    pub active_tool: ToolKind,
    pub tool_defaults: ToolDefaults,
    pub profiles: Vec<ToolDefaults>,
    /// Imported-image sessions use an explicit Save As destination.
    pub save_as: bool,
    /// Bounds all raw frames retained by the private helper.
    pub maximum_frame_bytes: u64,
}

/// A window or section's crop bounds and its visible monitor-local hit area, in global logical units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RegionTarget {
    /// A detected row of items sharing visual type, size and alignment.
    pub sibling_group: Option<Rect<GlobalLogical>>,
    /// Optional detected section; skipped while Alt selects the whole window.
    pub section: bool,
    pub bounds: Rect<GlobalLogical>,
    pub hit_bounds: Rect<GlobalLogical>,
}

/// Shared by hover presentation and daemon-owned click selection.
#[must_use]
pub fn region_target_at(
    targets: &[RegionTarget],
    desktops: &[Rect<GlobalLogical>],
    point: Point<GlobalLogical>,
) -> Option<Rect<GlobalLogical>> {
    region_target_at_with_sections(targets, desktops, point, true)
}

/// Resolve the same capture target set for hover and click, optionally bypassing sections.
#[must_use]
pub fn region_target_at_with_sections(
    targets: &[RegionTarget],
    desktops: &[Rect<GlobalLogical>],
    point: Point<GlobalLogical>,
    sections: bool,
) -> Option<Rect<GlobalLogical>> {
    let desktop = desktops.iter().find(|r| r.contains(point))?;
    Some(
        targets
            .iter()
            .find(|t| (sections || !t.section) && t.hit_bounds.contains(point))
            .map_or(*desktop, |t| t.bounds),
    )
}

/// Extend the most recently selected region to enclose the hovered target.
/// Shared by hover and click so the preview uses the exact committed bounds.
#[must_use]
pub fn region_extension(
    regions: &[CaptureRegion],
    selected: &[RegionId],
    target: Rect<GlobalLogical>,
) -> Option<(RegionId, Rect<GlobalLogical>)> {
    let region = selected
        .iter()
        .rev()
        .find_map(|id| regions.iter().find(|r| r.id == *id))?;
    Some((
        region.id,
        Rect {
            min: Point::new(
                region.rect.min.x.min(target.min.x),
                region.rect.min.y.min(target.min.y),
            ),
            max: Point::new(
                region.rect.max.x.max(target.max.x),
                region.rect.max.y.max(target.max.y),
            ),
        },
    ))
}

/// Immutable placement of one editor canvas surface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasOutput {
    pub output_name: String,
    /// Physical monitor geometry used to size and place the fullscreen surface.
    pub logical_rect: Rect<GlobalLogical>,
    /// Document coordinates fitted into this canvas, or `None` for a toolbar-only monitor.
    pub document_rect: Option<Rect<GlobalLogical>>,
}

/// Places a document in a monitor-local canvas without ever enlarging it.
///
/// Oversized documents are reduced proportionally to fit. Documents that
/// already fit retain a one-to-one logical scale and use integral offsets so
/// the renderer does not soften them by sampling across pixel boundaries.
#[must_use]
pub fn fit_document_to_canvas(
    document: Rect<GlobalLogical>,
    canvas_width: f64,
    canvas_height: f64,
) -> Rect<GlobalLogical> {
    let available_scale = (canvas_width / document.width()).min(canvas_height / document.height());
    let native_size = available_scale >= 1.0;
    let scale = available_scale.clamp(f64::MIN_POSITIVE, 1.0);
    let width = document.width() * scale;
    let height = document.height() * scale;
    let mut x = (canvas_width - width) / 2.0;
    let mut y = (canvas_height - height) / 2.0;
    if native_size {
        x = x.round();
        y = y.round();
    }
    Rect {
        min: Point::new(x, y),
        max: Point::new(x + width, y + height),
    }
}

/// The retained editor scene sent to the helper after semantic state changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasState {
    pub dim_amount: f64,
    /// Editor-only action feedback; never part of the exported content graph.
    pub notice: Option<String>,
    /// Explicit user-created regions, including their selection identities.
    pub regions: Vec<CaptureRegion>,
    /// Effective regions used solely to reveal source pixels through dimming.
    pub undimmed_regions: Vec<Rect<GlobalLogical>>,
    /// Export geometry, including padding and clipping, for editor-only guides.
    pub padded_regions: Vec<Rect<GlobalLogical>>,
    /// Final pixel scale, used for the original region's dimension badge.
    pub export_scale_120: u32,
    pub objects: Vec<SceneObject>,
    pub selected_regions: Vec<RegionId>,
    pub selected_objects: Vec<ObjectId>,
    /// Keeps rotation feedback active while the pointer leaves the corner.
    pub rotating_objects: bool,
    /// Active text editing is independent of object selection.
    pub editing_object: Option<ObjectId>,
    pub object_marquee: Option<Rect<GlobalLogical>>,
}

/// One incremental freehand segment, avoiding a growing scene serialization per motion.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CanvasStrokeSegment {
    pub from: Point<GlobalLogical>,
    pub to: Point<GlobalLogical>,
    pub width: f64,
    pub hardness: f64,
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

/// A committed scene rendered at export resolution, without editor controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportRequest {
    /// The private reply socket can receive a sealed RGBA descriptor.
    #[serde(default)]
    pub allow_shared: bool,
    pub request_id: u64,
    pub width: u32,
    pub height: u32,
    /// Global origin aligned to the export pixel grid, including negative coordinates.
    pub origin: Point<GlobalLogical>,
    pub scale: f64,
    pub output_names: Vec<String>,
    pub objects: Vec<SceneObject>,
}

/// One newline-delimited state update sent from the editor to the helper.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EditorControl {
    /// Updated hit targets for this capture; no scene or selection changes.
    RegionTargets {
        targets: Vec<RegionTarget>,
    },
    /// Starts the sole capture session in an already initialized helper.
    BeginSession {
        bootstrap: Box<EditorBootstrap>,
    },
    /// Followed by exactly `byte_len` PNG bytes on the private socket.
    ClipboardPng {
        request_id: u64,
        byte_len: usize,
    },
    RenderExport {
        request: Box<ExportRequest>,
    },
    /// RGBA pixels in an immutable anonymous fd carried by the control socket.
    CanvasSharedFrame {
        output_name: String,
        width: u32,
        height: u32,
        byte_len: usize,
        /// True only when the frame producer guarantees alpha is 255 throughout.
        known_opaque: bool,
    },
    CanvasState {
        state: Box<CanvasState>,
    },
    /// Replaces existing objects and all presentation metadata, in stream order.
    CanvasDelta {
        delta: Box<CanvasDelta>,
    },
    /// Active pen gesture only. The cached last object supplies the sample prefix.
    StrokeTail {
        update: Box<scene_delta::StrokeTail>,
    },
    CanvasStroke {
        segment: CanvasStrokeSegment,
    },
    TextEditor {
        active: bool,
        output_name: Option<String>,
        text: String,
        cursor_byte: usize,
    },
}

/// Finalization buttons exposed by the editor toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditorAction {
    Copy,
    Save,
    Pin,
    SendToPantry,
    SaveRegions,
    PinRegions,
    SendRegionsToPantry,
}

/// Stable wire representation of an object stacking action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EditorDirection {
    Backward,
    Forward,
    Front,
    Back,
}

/// One newline-delimited command emitted by the presentation helper.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EditorCommand {
    ClipboardClaimed {
        request_id: u64,
    },
    ClipboardFailed {
        request_id: u64,
    },
    /// Straight-alpha sRGB RGBA, either a sealed descriptor attached to
    /// this header or tightly packed bytes immediately following it.
    ExportReady {
        #[serde(default)]
        shared: bool,
        request_id: u64,
        width: u32,
        height: u32,
    },
    ExportFailed {
        request_id: u64,
        reason: String,
    },
    CanvasPointerPress {
        output_name: String,
        x: f64,
        y: f64,
        time: u32,
        button: u32,
        shift: bool,
        control: bool,
        alt: bool,
    },
    CanvasPointerMotion {
        output_name: String,
        x: f64,
        y: f64,
        shift: bool,
        control: bool,
        alt: bool,
    },
    CanvasPointerRelease {
        output_name: String,
        x: f64,
        y: f64,
        time: u32,
        button: u32,
        shift: bool,
        control: bool,
        alt: bool,
    },
    CanvasPointerLeave,
    Geometry {
        output_name: String,
        width: u32,
        height: u32,
        margin_top: u32,
    },
    KeyPressed {
        keysym: u32,
        utf8: Option<String>,
        shift: bool,
        control: bool,
        alt: bool,
        text_editor: bool,
    },
    /// A resolved editor action, shared by key bindings and direct UI controls.
    InvokeShortcut {
        action: cookie_cutter_core::shortcuts::ShortcutAction,
    },
    Ready,
    ActivateTool {
        tool: ToolKind,
    },
    /// End a held temporary selector without clearing its resulting selection.
    RestoreTool {
        tool: ToolKind,
    },
    Reorder {
        direction: EditorDirection,
    },
    Finalize {
        action: EditorAction,
        #[serde(skip_serializing_if = "Option::is_none")]
        save_path: Option<PathBuf>,
    },
    SetExportPadding {
        pixels: u32,
    },
    SelectProfile {
        index: u8,
        tool_defaults: Box<ToolDefaults>,
    },
    UpdateToolDefaults {
        tool_defaults: Box<ToolDefaults>,
    },
    UpdateSelectedObjectDefaults {
        object_id: ObjectId,
        tool_defaults: Box<ToolDefaults>,
    },
    TextEdited {
        output_name: String,
        text: String,
        cursor_byte: usize,
    },
    TextCursorMoved {
        output_name: String,
        cursor_byte: usize,
    },
    Closed,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cookie_cutter_core::{
        GlobalLogical, ObjectId, Point, Rect, ToolKind, config::ToolDefaults,
    };

    use super::{EditorBootstrap, EditorCommand, EditorControl, fit_document_to_canvas};

    #[test]
    fn late_target_update_round_trips_and_resolves_the_new_section() {
        let window = Rect::from_xywh(0., 0., 400., 300.).unwrap();
        let section = Rect::from_xywh(10., 10., 100., 200.).unwrap();
        let targets = vec![
            super::RegionTarget {
                sibling_group: None,
                section: true,
                bounds: section,
                hit_bounds: section,
            },
            super::RegionTarget {
                sibling_group: None,
                section: false,
                bounds: window,
                hit_bounds: window,
            },
        ];
        let wire = serde_json::to_vec(&EditorControl::RegionTargets { targets }).unwrap();
        let EditorControl::RegionTargets { targets } = serde_json::from_slice(&wire).unwrap()
        else {
            panic!("wrong update")
        };
        assert_eq!(
            super::region_target_at(&targets, &[window], Point::new(20., 20.)),
            Some(section)
        );
        assert_eq!(
            super::region_target_at_with_sections(&targets, &[window], Point::new(20., 20.), false),
            Some(window)
        );
    }
    #[test]
    fn imported_document_is_only_reduced_and_native_size_is_pixel_aligned() {
        let small = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 641.0, 479.0).unwrap();
        let native = fit_document_to_canvas(small, 1_920.0, 1_080.0);
        assert_eq!(native.width().to_bits(), 641.0_f64.to_bits());
        assert_eq!(native.height().to_bits(), 479.0_f64.to_bits());
        assert_eq!(native.min.x.to_bits(), 640.0_f64.to_bits());
        assert_eq!(native.min.y.to_bits(), 301.0_f64.to_bits());

        let large = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 4_000.0, 3_000.0).unwrap();
        let reduced = fit_document_to_canvas(large, 1_920.0, 1_080.0);
        assert_eq!(reduced.min.y.to_bits(), 0.0_f64.to_bits());
        assert_eq!(reduced.height().to_bits(), 1_080.0_f64.to_bits());
        assert_eq!(reduced.width().to_bits(), 1_440.0_f64.to_bits());
        assert_eq!(reduced.min.x.to_bits(), 240.0_f64.to_bits());
    }

    #[test]
    fn semantic_shortcuts_round_trip_and_reject_unknown_actions() {
        let encoded = r#"{"kind":"invoke-shortcut","action":"move_left_faster"}"#;
        let command: EditorCommand = serde_json::from_str(encoded).unwrap();
        assert_eq!(
            serde_json::to_value(command).unwrap(),
            serde_json::from_str::<serde_json::Value>(encoded).unwrap()
        );
        assert!(
            serde_json::from_str::<EditorCommand>(
                r#"{"kind":"invoke-shortcut","action":"unknown"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn bootstrap_and_commands_round_trip_without_untyped_fields() {
        let bootstrap = EditorBootstrap {
            editor: cookie_cutter_core::config::EditorConfig::default(),
            pantry: cookie_cutter_core::config::PantryConfig::default(),
            rolling_pin: cookie_cutter_core::config::RollingPinConfig::default(),
            region_targets: vec![],
            output_names: vec!["DP-1".to_owned(), "DP-2".to_owned()],
            canvas_outputs: vec![],
            active_tool: ToolKind::Arrow,
            tool_defaults: ToolDefaults::default(),
            profiles: cookie_cutter_core::config::ToolProfiles::default().tools(),
            save_as: true,
            maximum_frame_bytes: 1024 * 1024 * 1024,
        };
        let encoded = serde_json::to_string(&bootstrap).unwrap();
        let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(value["rolling_pin"]["enable"], serde_json::json!(false));
        assert_eq!(
            value["rolling_pin"]["command"],
            serde_json::json!("rolling-pin")
        );
        let decoded: EditorBootstrap = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.output_names, bootstrap.output_names);
        assert_eq!(decoded.active_tool, ToolKind::Arrow);
        assert!(decoded.save_as);
        assert_eq!(decoded.rolling_pin, bootstrap.rolling_pin);

        let mut disabled = value.clone();
        disabled["rolling_pin"] = serde_json::json!({
            "enable": false,
            "command": "/opt/my rolling-pin"
        });
        let decoded: EditorBootstrap = serde_json::from_value(disabled).unwrap();
        assert!(!decoded.rolling_pin.enable);
        assert_eq!(decoded.rolling_pin.command, "/opt/my rolling-pin");
        for field in [
            "editor",
            "pantry",
            "rolling_pin",
            "region_targets",
            "profiles",
            "maximum_frame_bytes",
        ] {
            let mut incomplete = value.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<EditorBootstrap>(incomplete).is_err(),
                "{field}"
            );
        }

        let command = EditorCommand::ActivateTool {
            tool: ToolKind::Text,
        };
        let encoded = serde_json::to_string(&command).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::ActivateTool {
                tool: ToolKind::Text
            }
        ));

        let command = EditorCommand::Finalize {
            action: super::EditorAction::Save,
            save_path: Some(PathBuf::from("/tmp/edited.png")),
        };
        let encoded = serde_json::to_string(&command).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::Finalize {
                action: super::EditorAction::Save,
                save_path: Some(path),
            } if path == std::path::Path::new("/tmp/edited.png")
        ));

        let mut defaults = ToolDefaults::default();
        defaults.pencil.width = 17.5;
        let command = EditorCommand::UpdateToolDefaults {
            tool_defaults: Box::new(defaults),
        };
        let encoded = serde_json::to_string(&command).unwrap();
        let decoded: EditorCommand = serde_json::from_str(&encoded).unwrap();
        assert!(matches!(
            decoded,
            EditorCommand::UpdateToolDefaults { tool_defaults }
                if tool_defaults.pencil.width.to_bits() == 17.5_f64.to_bits()
        ));

        let object_id = ObjectId::new();
        let command = EditorCommand::UpdateSelectedObjectDefaults {
            object_id,
            tool_defaults: Box::new(ToolDefaults::default()),
        };
        let encoded = serde_json::to_string(&command).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::UpdateSelectedObjectDefaults {
                object_id: decoded,
                ..
            } if decoded == object_id
        ));

        let geometry = EditorCommand::Geometry {
            output_name: "DP-2".to_owned(),
            width: 980,
            height: 117,
            margin_top: 12,
        };
        let encoded = serde_json::to_string(&geometry).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::Geometry {
                output_name,
                width: 980,
                height: 117,
                margin_top: 12,
            } if output_name == "DP-2"
        ));

        let right_press = EditorCommand::CanvasPointerPress {
            output_name: "DP-1".to_owned(),
            x: 50.0,
            y: 70.0,
            time: 123,
            button: 3,
            shift: false,
            control: false,
            alt: false,
        };
        let encoded = serde_json::to_string(&right_press).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::CanvasPointerPress {
                output_name,
                button: 3,
                ..
            } if output_name == "DP-1"
        ));

        let text = EditorCommand::TextEdited {
            output_name: "DP-2".to_owned(),
            text: "first\nsecond".to_owned(),
            cursor_byte: 12,
        };
        let encoded = serde_json::to_string(&text).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorCommand::TextEdited {
                output_name,
                text,
                cursor_byte: 12,
            } if output_name == "DP-2" && text == "first\nsecond"
        ));

        let control = EditorControl::TextEditor {
            active: true,
            output_name: Some("DP-2".to_owned()),
            text: "first\nsecond".to_owned(),
            cursor_byte: 12,
        };
        let encoded = serde_json::to_string(&control).unwrap();
        assert!(matches!(
            serde_json::from_str(&encoded).unwrap(),
            EditorControl::TextEditor {
                active: true,
                output_name: Some(output_name),
                text,
                cursor_byte: 12,
            } if output_name == "DP-2" && text == "first\nsecond"
        ));
    }
}
