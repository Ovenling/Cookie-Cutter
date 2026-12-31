//! Opt-in component timing probe; never compiled into a shipping daemon.
use super::*;
use crate::editor::scene_sync::SceneSender;
use cookie_cutter_editor_protocol::{CanvasState, EditorControl};
use std::{hint::black_box, path::PathBuf, time::Instant};

// Keep these calls equivalent to sync_ui_canvas. The probe measures snapshot
// construction, not Wayland dispatch, export geometry, pipe I/O or GPU work.
fn snapshot(controller: &EditorController) -> CanvasState {
    let document = controller.presentation_document();
    let undimmed_regions = controller.presentation_undimmed_regions(&document);
    let chrome = controller.presentation_chrome();
    CanvasState {
        dim_amount: 0.0,
        notice: None,
        regions: document.capture_regions,
        undimmed_regions,
        padded_regions: Vec::new(),
        export_scale_120: 120,
        objects: document.scene_objects,
        selected_regions: document.selection.region_ids,
        selected_objects: document.selection.object_ids,
        rotating_objects: controller.rotating_objects(),
        editing_object: controller.editing_object(),
        object_marquee: chrome.object_marquee,
    }
}

#[test]
#[ignore = "opt-in deterministic scene preparation and wire performance probe"]
fn scene_update_performance_probe() {
    let report = PathBuf::from(std::env::var("COOKIE_CUTTER_SCENE_PROBE_REPORT").unwrap());
    std::fs::create_dir_all(&report).unwrap();
    let fixture = PathBuf::from(std::env::var("COOKIE_CUTTER_SCENE_PROBE_FIXTURE").unwrap());
    if std::env::var("COOKIE_CUTTER_SCENE_PROBE_MODE").as_deref() == Ok("encode") {
        let states: Vec<CanvasState> =
            serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
        let mut sender = SceneSender::default();
        let mut received = None;
        let mut controls = Vec::new();
        for state in states {
            let expected = serde_json::to_value(&state).unwrap();
            sender
                .send(state, |control| {
                    let bytes = serde_json::to_vec(control).unwrap();
                    let control: EditorControl = serde_json::from_slice(&bytes).unwrap();
                    match control.clone() {
                        EditorControl::CanvasState { state } => received = Some(*state),
                        EditorControl::CanvasDelta { delta } => {
                            delta.apply_to(received.as_mut().unwrap()).unwrap();
                        }
                        _ => unreachable!(),
                    }
                    assert_eq!(
                        serde_json::to_value(received.as_ref().unwrap()).unwrap(),
                        expected
                    );
                    controls.push(control);
                    Ok(())
                })
                .unwrap();
        }
        std::fs::write(
            report.join("controls.json"),
            serde_json::to_vec(&controls).unwrap(),
        )
        .unwrap();
        return;
    }
    let objects: Vec<SceneObject> =
        serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
    let object_count = objects.len();
    let retained_bytes: u64 = objects
        .iter()
        .map(|o| o.retained_memory_bytes().unwrap())
        .sum();
    let mut controller = EditorController::new_with_capture_regions(
        &Config::default(),
        vec![
            Rect::from_xywh(0., 0., 1920., 1080.).unwrap(),
            Rect::from_xywh(1920., 0., 1920., 1080.).unwrap(),
        ],
    )
    .unwrap();
    controller.document.scene_objects = objects;
    let original_x = controller.document.scene_objects[0].transform.tx;
    let iterations: u32 = std::env::var("COOKIE_CUTTER_SCENE_PROBE_ITERATIONS")
        .unwrap_or_else(|_| "100".into())
        .parse()
        .unwrap();
    let metadata = std::env::var("COOKIE_CUTTER_SCENE_PROBE_CHANGE").as_deref() == Ok("metadata");
    for _ in 0..20 {
        black_box(snapshot(&controller));
    }
    let started = Instant::now();
    for _ in 0..u64::from(iterations) * 10 {
        black_box(snapshot(&controller));
    }
    let snapshot_us = started.elapsed().as_secs_f64() * 1_000_000. / (f64::from(iterations) * 10.);

    let mut wire_bytes = 0;
    let mut encode_us = 0.;
    let mut decode_us = 0.;
    let mut prepare_send_us = 0.;
    let mut metadata_fast_updates = 0;
    let mut received = snapshot(&controller);
    let mut sender = SceneSender::default();
    for i in 0..iterations {
        if metadata {
            controller.document.selection.object_ids = if i % 2 == 0 {
                vec![controller.document.scene_objects[0].id]
            } else {
                Vec::new()
            };
        } else {
            controller.document.scene_objects[0].transform.tx =
                original_x + f64::from(1 - i % 2) * 8.;
        }
        let preparation_started = Instant::now();
        let mut bytes = Vec::new();
        let mut started = Instant::now();
        let sent_metadata = metadata
            && controller
                .borrowed_presentation_objects()
                .is_some_and(|objects| {
                    sender
                        .try_send_metadata(
                            objects,
                            || controller.presentation_metadata(0., None),
                            |control| {
                                serde_json::to_writer(&mut bytes, control)
                                    .map_err(|error| error.to_string())
                            },
                        )
                        .unwrap()
                });
        if sent_metadata {
            metadata_fast_updates += 1;
        } else {
            let state = snapshot(&controller);
            started = Instant::now();
            sender
                .send(state, |control| {
                    serde_json::to_writer(&mut bytes, control).map_err(|error| error.to_string())
                })
                .unwrap();
        }
        encode_us += started.elapsed().as_secs_f64() * 1_000_000.;
        prepare_send_us += preparation_started.elapsed().as_secs_f64() * 1_000_000.;
        wire_bytes += bytes.len();
        let started = Instant::now();
        let decoded: EditorControl = serde_json::from_slice(&bytes).unwrap();
        match decoded {
            EditorControl::CanvasState { state } => {
                black_box(received.objects != state.objects);
                received = *state;
            }
            EditorControl::CanvasDelta { delta } => {
                black_box(delta.apply_to(&mut received).unwrap());
            }
            _ => panic!("expected scene update"),
        }
        assert_eq!(received.objects.len(), object_count);
        decode_us += started.elapsed().as_secs_f64() * 1_000_000.;
    }
    controller.document.scene_objects[0].transform.tx = original_x;
    controller.document.selection.object_ids.clear();
    std::fs::write(
        report.join("canonical-state.json"),
        serde_json::to_vec(&snapshot(&controller)).unwrap(),
    )
    .unwrap();
    let result = serde_json::json!({
        "snapshot_us": snapshot_us,
        "encode_us": encode_us / f64::from(iterations),
        "decode_us": decode_us / f64::from(iterations),
        "prepare_send_us": prepare_send_us / f64::from(iterations),
        "metadata_fast_updates": metadata_fast_updates,
        "wire_bytes": wire_bytes / usize::try_from(iterations).unwrap(),
        "objects": object_count,
        "object_retained_bytes": retained_bytes,
        "sender_cache_bytes": sender.cached_bytes(),
        "iterations": iterations,
        "peak_rss_kib": std::fs::read_to_string("/proc/self/status").unwrap()
            .lines().find_map(|line| line.strip_prefix("VmHWM:")
                .map(|value| value.split_whitespace().next().unwrap().parse::<u64>().unwrap())).unwrap(),
    });
    std::fs::write(
        report.join("timings.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    eprintln!("SCENE_PROBE {result}");
}
