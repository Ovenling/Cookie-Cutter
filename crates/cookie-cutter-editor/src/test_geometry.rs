//! Opt-in geometry observations for tests on an owned compositor, never image data.
use std::{collections::BTreeMap, sync::OnceLock};
type Geometry = BTreeMap<String, [f32; 4]>;

fn enabled() -> bool {
    if cfg!(test) {
        return true;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST").as_deref() == Ok("1")
            && std::env::var("COOKIE_CUTTER_TEST_UI_GEOMETRY").as_deref() == Ok("1")
    })
}
pub fn begin_pass(ctx: &egui::Context) {
    if enabled() {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("test-geometry"), Geometry::new()));
    }
}
pub fn record(ctx: &egui::Context, label: &str, rect: egui::Rect) {
    if enabled() {
        ctx.data_mut(|d| {
            d.get_temp_mut_or_default::<Geometry>(egui::Id::new("test-geometry"))
                .insert(
                    label.to_owned(),
                    [rect.left(), rect.top(), rect.right(), rect.bottom()],
                );
        });
    }
}
pub fn report(ctx: &egui::Context, output: &str) {
    if !enabled() {
        return;
    }
    if let Some(rect) = ctx.memory(|m| m.area_rect(egui::Id::new("toolbar"))) {
        record(ctx, "panel", rect);
    }
    let geometry = ctx.data_mut(|d| {
        d.get_temp::<Geometry>(egui::Id::new("test-geometry"))
            .unwrap_or_default()
    });
    let line = serde_json::json!({"output":output,"widgets":geometry}).to_string();
    ctx.data_mut(|d| {
        let previous = d.get_temp_mut_or_default::<String>(egui::Id::new("test-geometry-previous"));
        if previous != &line {
            eprintln!("Cookie Cutter test geometry: {line}");
            *previous = line;
        }
    });
}
