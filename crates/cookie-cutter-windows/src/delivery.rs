//! Finalize the frozen document through the same renderer as the preview.
//! Only publish a batch after all region masks, effects and PNGs succeeded.

#[path = "delivery/clipboard.rs"]
mod clipboard;
#[path = "delivery/hold.rs"]
mod hold;
pub use hold::capture_hold;
#[path = "delivery/notice.rs"]
mod notice;
#[path = "delivery/transfer.rs"]
pub mod pantry;
#[path = "delivery/save.rs"]
mod save;

use cookie_cutter_core::{Config, EditorDocument, ExportPlanner, capture_region_groups};
use cookie_cutter_editor_protocol::EditorAction;
use cookie_cutter_render::{CapturedOutput, ReferenceRenderer, encode_png};
use std::path::PathBuf;

struct Export {
    png: Vec<u8>,
    left: f64,
    top: f64,
}

pub fn deliver(
    action: EditorAction,
    save_path: Option<PathBuf>,
    doc: &EditorDocument,
    captures: &[CapturedOutput],
    config: &Config,
    padding: u32,
) -> Result<(), String> {
    config.validate().map_err(|e| e.to_string())?;
    let outputs = captures
        .iter()
        .map(|c| c.snapshot.clone())
        .collect::<Vec<_>>();
    let groups = match action {
        EditorAction::SaveRegions
        | EditorAction::PinRegions
        | EditorAction::SendRegionsToPantry => capture_region_groups(&doc.capture_regions),
        _ => vec![doc.capture_regions.clone()],
    };
    if groups.is_empty() {
        return Err("Select a region first.".into());
    }
    let planner = ExportPlanner::new(&config.limits);
    let mut remaining = config.limits.maximum_image_memory_bytes();
    let mut exports = Vec::new();
    for group in groups {
        // Group on the original regions. Padding never joins two separate exports.
        let preflight = planner
            .preflight_with_padding(&group, &outputs, padding)
            .map_err(|e| e.to_string())?;
        if preflight
            .memory_estimate()
            .estimated_peak_image_memory_bytes
            > remaining
        {
            return Err("The combined images exceed the configured memory limit.".into());
        }
        let plan = preflight.build_plan();
        let image = ReferenceRenderer
            .render_with_budget(&plan, captures, doc, remaining)
            .map_err(|e| e.to_string())?;
        let png = encode_png(&image).map_err(|e| e.to_string())?;
        if action == EditorAction::Copy {
            clipboard::copy(&image, &png)?;
            notice::show(&config.notifications, true);
            return Ok(());
        }
        let png = match action {
            EditorAction::SendToPantry | EditorAction::SendRegionsToPantry => {
                pantry::prepare(&image, png)?
            }
            _ => png,
        };
        remaining = remaining
            .checked_sub(png.capacity() as u64)
            .ok_or("Encoded images exceed the configured memory limit.")?;
        exports.push(Export {
            png,
            left: plan.bounds_gls.min.x,
            top: plan.bounds_gls.min.y,
        });
    }

    match action {
        EditorAction::Save | EditorAction::SaveRegions => {
            save::publish(&config.save, save_path, &exports)?;
            notice::show(&config.notifications, false);
            Ok(())
        }
        EditorAction::Pin | EditorAction::PinRegions => pantry::pin(&config.rolling_pin, exports),
        EditorAction::SendToPantry | EditorAction::SendRegionsToPantry => {
            pantry::send(&config.pantry, exports)
        }
        EditorAction::Copy => unreachable!("single clipboard image handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::{ColorDescription, OutputSnapshot, OutputTransform, Rect};
    use cookie_cutter_render::Image;
    use std::fs;

    #[test]
    fn copied_regions_keep_clear_gaps_and_batch_grouping_precedes_padding() {
        let config = Config::default();
        let mut doc = EditorDocument::from_config(&config).unwrap();
        for (x, width) in [(-4., 2.), (-3., 2.), (2., 2.)] {
            doc.add_region(Rect::from_xywh(x, 0., width, 2.).unwrap())
                .unwrap();
        }
        let output = OutputSnapshot::new(
            "fixture",
            Rect::from_xywh(-4., 0., 8., 2.).unwrap(),
            8,
            2,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let pixels = Image::from_rgba(8, 2, [1, 2, 3, 255].repeat(16)).unwrap();
        let captures = [CapturedOutput::new(output, pixels).unwrap()];
        let directory = std::env::temp_dir().join(format!("cc-delivery-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("all.png");
        deliver(
            EditorAction::Save,
            Some(path.clone()),
            &doc,
            &captures,
            &config,
            0,
        )
        .unwrap();
        let combined = image::open(&path).unwrap().to_rgba8();
        assert_eq!(combined.dimensions(), (8, 2));
        assert_eq!(combined.get_pixel(3, 0).0, [0, 0, 0, 0]);
        assert_eq!(combined.get_pixel(6, 1).0, [1, 2, 3, 255]);
        let path = directory.join("batch.png");
        deliver(
            EditorAction::SaveRegions,
            Some(path.clone()),
            &doc,
            &captures,
            &config,
            4,
        )
        .unwrap();
        assert_eq!(image::image_dimensions(&path).unwrap(), (7, 2));
        assert_eq!(
            image::image_dimensions(directory.join("batch-2.png")).unwrap(),
            (6, 2)
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 3);
        fs::remove_dir_all(directory).unwrap();
    }
}
