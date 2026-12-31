//! Private-compositor controller integration with generated pixels only.
use cookie_cutter_core::{ImageMemoryBudget, config::Config, scene::SceneObjectPayload};
use cookie_cutter_daemon::{EditorEvent, EditorOutcome, prepare_capture, spawn_editor_budgeted};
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
        let pixel = [40_u8, 80, 120, 255];
        let pixels = pixel.repeat(usize::try_from(u64::from(width) * u64::from(height))?);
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
    let config = Config::default();
    let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
    let mut editor = spawn_editor_budgeted(capture, config, budget.clone())?;
    let deadline = Instant::now() + Duration::from_secs(90);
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
                            serde_json::json!({"kind":"finalize","attempt":attempts,"action":format!("{action:?}"),"width":export.image.width(),"height":export.image.height(),"bounds":export.plan.bounds_gls,"outputs":export.plan.intersecting_output_ids})
                        );
                    }
                    if attempts < 4 {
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
            let pointed = document
                .scene_objects
                .iter()
                .filter(
                    |o| matches!(&o.payload,SceneObjectPayload::Step(step) if step.start.is_some()),
                )
                .count();
            println!(
                "{}",
                serde_json::json!({"kind":"finished","objects":document.scene_objects.len(),"pointed_steps":pointed,"regions":document.capture_regions.len(),"unmap_confirmed":editor.is_unmap_confirmed()})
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
