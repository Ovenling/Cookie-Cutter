//! Official Lucide glyphs, embedded and colored by the current egui theme.
use egui::{Align2, Color32, FontFamily, FontId, Rect, Vec2};

pub const FONT_NAME: &str = "Lucide";
pub const FONT_DATA: &[u8] = include_bytes!("../assets/lucide/lucide.ttf");

pub fn button(ui: &mut egui::Ui, label: &str, selected: Option<bool>) -> egui::Response {
    let icon_id = egui::Id::new("button-icon");
    let atoms = (egui::Atom::custom(icon_id, Vec2::splat(16.0)), label);
    let button = match selected {
        Some(selected) => egui::Button::selectable(selected, atoms),
        None => egui::Button::new(atoms).frame(false),
    };
    let result = button.atom_ui(ui);
    if let Some(rect) = result.rect(icon_id) {
        let color = ui
            .style()
            .interact_selectable(&result.response, selected.unwrap_or(false))
            .text_color();
        paint(ui.painter(), rect, label, color);
    }
    crate::test_geometry::record(ui.ctx(), label, result.response.rect);
    result.response.on_hover_text(label)
}

pub(crate) fn paint(painter: &egui::Painter, rect: Rect, label: &str, color: Color32) {
    if let Some(glyph) = glyph(label) {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            FontId::new(rect.height(), FontFamily::Name(FONT_NAME.into())),
            color,
        );
    }
}

fn glyph(label: &str) -> Option<&'static str> {
    Some(match label {
        "Search" => "\u{e151}",                   // search
        "Capture" => "\u{e064}",                  // camera
        "Editor" => "\u{e29a}",                   // sliders-horizontal
        "Tools" => "\u{e1b1}",                    // wrench
        "Profiles" => "\u{e529}",                 // layers
        "Notifications" => "\u{e059}",            // bell
        "Rolling Pin" => "\u{e259}",              // pin
        "Limits" => "\u{e1bf}",                   // gauge
        "Shortcuts" => "\u{e284}",                // keyboard
        "Unsaved changes" => "\u{e31f}",          // file-edit
        "QR" => "\u{e1df}",                       // qr-code
        "Region" => "\u{e257}",                   // scan
        "Select" => "\u{e1c3}",                   // mouse-pointer-2
        "Pencil" => "\u{e1f9}",                   // pencil
        "Pen" => "\u{e1f9}",                      // pencil
        "Brush" => "\u{e2e7}",                    // paintbrush
        "Rectangle" => "\u{e376}",                // rectangle-horizontal
        "Shapes" => "\u{e4b3}",                   // shapes
        "Ellipse" => "\u{e076}",                  // circle
        "Heart" => "\u{e0f2}",                    // heart
        "Star" => "\u{e176}",                     // star
        "N-gon" => "\u{e52b}",                    // pentagon
        "Triangle" => "\u{e192}",                 // triangle
        "Diamond" => "\u{e2d2}",                  // diamond
        "Hexagon" => "\u{e0f3}",                  // hexagon
        "Arrow" => "\u{e04d}",                    // arrow-up-right
        "Step" => "\u{e1d1}",                     // list-ordered
        "Text" => "\u{e198}",                     // type
        "Align text left" => "\u{e185}",          // text-align-start
        "Align text center" => "\u{e182}",        // text-align-center
        "Align text right" => "\u{e183}",         // text-align-end
        "Alignment" => "\u{e0e9}",                // grid-3x3
        "Decrease" => "\u{e11c}",                 // minus
        "Increase" => "\u{e13d}",                 // plus
        "Highlight" | "Highlights" => "\u{e257}", // scan
        "Blur highlight" => "\u{e59c}",           // blend
        "Blur" => "\u{e59c}",                     // blend
        "Strong blur" => "\u{e59c}",              // blend
        "Privacy" | "Smart censor" => "\u{e158}", // shield
        "Pixelate" => "\u{e4ff}",                 // grid-2x2
        "Strong pixelate" => "\u{e0e9}",          // grid-3x3
        "Censor" => "\u{e538}",                   // scan-text
        "Eraser" => "\u{e28f}",                   // eraser
        "Unbind" | "Remove" => "\u{e18e}",        // trash-2
        "Restore" => "\u{e148}",                  // rotate-ccw
        "Undo" => "\u{e2a1}",                     // undo-2
        "Redo" => "\u{e2a0}",                     // redo-2
        "Lower" => "\u{e042}",                    // arrow-down
        "Raise" => "\u{e04a}",                    // arrow-up
        "Bring to front" => "\u{e4ef}",           // bring-to-front
        "Bring to back" => "\u{e4f3}",            // send-to-back
        "Open link" => "\u{e0b9}",                // external-link
        "Pantry" => "\u{e0f7}",                   // inbox
        "Send to Pantry" => "\u{e0f7}",           // inbox
        "Copy" => "\u{e09e}",                     // copy
        "Pin" => "\u{e259}",                      // pin
        "Save" => "\u{e14d}",                     // save
        "Save as..." => "\u{e14d}",               // save
        "Close" => "\u{e1b2}",                    // x
        "Dismiss QR result" => "\u{e1b2}",        // x
        "Next code" => "\u{e06f}",                // chevron-right
        "Previous code" => "\u{e06e}",            // chevron-left
        "Step up" => "\u{e070}",                  // chevron-up
        "Checked" => "\u{e06c}",                  // check
        "Menu arrow" => "\u{e06d}",               // chevron-down
        "Drag panel" => "\u{e0eb}",               // grip-vertical
        _ => return None,
    })
}

pub fn combo_icon(ui: &egui::Ui, rect: Rect, visuals: &egui::style::WidgetVisuals, _: bool) {
    paint(ui.painter(), rect, "Menu arrow", visuals.text_color());
}

/// An icon-only button with the same hit target as the QR result controls.
pub fn control(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let response = ovenling_ui::tool_button(ui, label, enabled, |p, r, c| paint(p, r, label, c));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    crate::test_geometry::record(ui.ctx(), label, response.rect);
    response
}
