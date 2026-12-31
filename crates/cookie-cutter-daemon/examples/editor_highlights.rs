//! Native highlight acceptance fixture with generated text and checker pixels only.
use cookie_cutter_core::{
    Affine, ColorDescription, EditorDocument, ExportPlanner, ImageMemoryBudget, OutputSnapshot,
    OutputTransform, Rect, SceneObject, TextAlignment, TextWeight,
    config::Config,
    scene::{Rgba, SceneObjectPayload, TextObject},
};
use cookie_cutter_daemon::{EditorEvent, EditorOutcome, prepare_capture, spawn_editor_budgeted};
use cookie_cutter_render::{CapturedOutput, Image, ReferenceRenderer, encode_png};
use cookie_cutter_wayland::{
    CaptureBackend, CaptureBytes, CaptureFrame, CaptureFrameLayout, CaptureTransaction,
    PresentationTimestamp, ShmPixelFormat, WaylandDiscovery,
};
use std::{
    error::Error,
    path::PathBuf,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn Error>> {
    if std::env::var("COOKIE_CUTTER_PRIVATE_COMPOSITOR_TEST").as_deref() != Ok("1") {
        return Err("synthetic editor requires a private compositor".into());
    }
    let directory = PathBuf::from(std::env::args().nth(1).ok_or("result directory required")?);
    std::fs::create_dir_all(&directory)?;
    let final_attempt: usize = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "6".into())
        .parse()?;
    let config = Config::default();
    let discovery = WaylandDiscovery::connect_to_env()?;
    let snapshot = discovery.snapshot();
    let mut frames = Vec::new();
    for (index, output) in snapshot.outputs.iter().enumerate() {
        if !output
            .name
            .as_deref()
            .is_some_and(|n| n.starts_with("HEADLESS-"))
        {
            return Err("refusing non-headless output".into());
        }
        let mode = output
            .modes
            .iter()
            .find(|mode| mode.current)
            .ok_or("current physical mode missing")?;
        let (width, height) = (mode.width, mode.height);
        let width = u32::try_from(width)?;
        let height = u32::try_from(height)?;
        let source_snapshot = OutputSnapshot::new(
            "source",
            Rect::from_xywh(0., 0., 1280., 720.)?,
            width,
            height,
            OutputTransform::Normal,
            width * 120 / 1280,
            ColorDescription::Srgb,
        )?;
        let mut pixels = vec![255_u8; usize::try_from(u64::from(width) * u64::from(height) * 4)?];
        let scale = f64::from(width) / 1280.;
        for y in 0..height {
            for x in 0..width {
                let lx = f64::from(x) / scale;
                let ly = f64::from(y) / scale;
                if (760. ..1200.).contains(&lx) && (300. ..520.).contains(&ly) {
                    let value = if (x / 3 + y / 3) % 2 == 0 { 0 } else { 255 };
                    let offset =
                        usize::try_from((u64::from(y) * u64::from(width) + u64::from(x)) * 4)?;
                    pixels[offset..offset + 3].fill(value);
                }
            }
        }
        let mut document = EditorDocument::from_config(&config)?;
        document.add_region(source_snapshot.logical_rect)?;
        document.add_object(SceneObject::new(
            Affine::new(1., 0., 0., 1., 300., 320.),
            Rect::from_xywh(0., 0., 500., 50.)?,
            SceneObjectPayload::Text(TextObject {
                vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
                box_height: None,
                text: "Hello highlight world".into(),
                font_family: "sans-serif".into(),
                resolved_faces: Vec::new(),
                font_size: 28.,
                wrap_width: None,
                alignment: TextAlignment::Left,
                weight: TextWeight::Normal,
                color: Rgba {
                    red: 0.,
                    green: 0.,
                    blue: 0.,
                    alpha: 1.,
                },
            }),
        )?)?;
        let plan = ExportPlanner::new(&config.limits).plan(
            &document.capture_regions,
            std::slice::from_ref(&source_snapshot),
        )?;
        let image = ReferenceRenderer.render(
            &plan,
            &[CapturedOutput::new(
                source_snapshot,
                Image::from_rgba(width, height, pixels)?,
            )?],
            &document,
        )?;
        std::fs::write(
            directory.join(format!("source-{}.png", index + 1)),
            encode_png(&image)?,
        )?;
        let pixels = image.as_rgba().to_vec();
        frames.push(CaptureFrame {
            transaction_index: index,
            output: output.clone(),
            layout: CaptureFrameLayout {
                width,
                height,
                stride: width.checked_mul(4).ok_or("stride overflow")?,
                format: ShmPixelFormat::Abgr8888,
            },
            buffer_transform: cookie_cutter_wayland::OutputTransform::Normal,
            source_y_inverted: false,
            source_flags: 0,
            presentation_timestamp: PresentationTimestamp {
                seconds: 1,
                nanoseconds: 0,
            },
            damage: Vec::new(),
            bytes: CaptureBytes::from_vec(pixels),
        });
    }
    let transaction = CaptureTransaction {
        backend: CaptureBackend::ExtImageCopy,
        topology_generation: snapshot.generation,
        frames,
    };
    let capture = prepare_capture(&transaction)?;
    drop(transaction);
    drop(discovery);
    let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
    let mut editor = spawn_editor_budgeted(capture, config, budget.clone())?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut attempts = 0;
    loop {
        if Instant::now() > deadline {
            editor.cancel()?;
            return Err("synthetic editor timeout".into());
        }
        let event = match editor.recv_event_timeout(Duration::from_millis(20)) {
            Ok(event) => event,
            Err(cookie_cutter_daemon::EditorCommandError::Disconnected) => break,
            Err(error) => return Err(error.into()),
        };
        if let Some(event) = event {
            match event {
                EditorEvent::Mapped { output_count, .. } => println!(
                    "{}",
                    serde_json::json!({"kind":"mapped","outputs":output_count})
                ),
                EditorEvent::FinalizeRequested {
                    request_id,
                    action,
                    exports,
                    ..
                } => {
                    attempts += 1;
                    for (index, export) in exports.iter().enumerate() {
                        std::fs::write(
                            directory.join(if index == 0 {
                                format!("export-{attempts}.png")
                            } else {
                                format!("export-{attempts}-{}.png", index + 1)
                            }),
                            &export.png,
                        )?;
                        println!(
                            "{}",
                            serde_json::json!({"kind":"finalize","attempt":attempts,"action":format!("{action:?}"),"width":export.image.width(),"height":export.image.height()})
                        );
                    }
                    if attempts < final_attempt {
                        editor.finalize_failed(
                            request_id,
                            "Synthetic destination failure; retry is available",
                        )?;
                    } else {
                        if !editor.try_claim_finalization(request_id)
                            || !editor.try_commit_finalization(request_id)
                        {
                            return Err("publication claim failed".into());
                        }
                        editor.finalize_succeeded(request_id)?;
                    }
                }
                EditorEvent::FinalizationFailed { .. } => {
                    println!("{}", serde_json::json!({"kind":"failed"}));
                }
                EditorEvent::NoRegionInstructionShown => {
                    return Err("whole-desktop finalization was rejected".into());
                }
            }
        }
        if editor.is_finished() {
            break;
        }
    }
    let outcome = editor.finish()?;
    match &outcome {
        EditorOutcome::Finalize { document, .. } => {
            std::fs::write(
                directory.join("final-document.json"),
                serde_json::to_vec_pretty(
                    &serde_json::json!({"objects": document.scene_objects, "regions": document.capture_regions}),
                )?,
            )?;
            println!(
                "{}",
                serde_json::json!({"kind":"finished","objects":document.scene_objects.len(),"regions":document.capture_regions.len(),"unmap_confirmed":editor.is_unmap_confirmed()})
            );
        }
        EditorOutcome::Cancelled { .. } => return Err("unexpected cancellation".into()),
    }
    drop(outcome);
    drop(editor);
    println!(
        "{}",
        serde_json::json!({"kind":"released","image_bytes":budget.in_use()})
    );
    if budget.in_use() != 0 {
        return Err("editor memory lease remained after teardown".into());
    }
    Ok(())
}
