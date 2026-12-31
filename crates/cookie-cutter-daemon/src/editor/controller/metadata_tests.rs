use super::*;
use crate::editor::scene_sync::SceneSender;
use cookie_cutter_editor_protocol::{CanvasState, EditorControl};

fn controller() -> EditorController {
    let mut c = EditorController::new_with_capture_regions(
        &Config::default(),
        vec![Rect::from_xywh(-1280., 0., 3840., 720.).unwrap()],
    )
    .unwrap();
    let mut objects:Vec<SceneObject>=serde_json::from_str(r#"[{"id":"00000000-0000-0000-0000-000000000001","transform":{"xx":1.0,"xy":0.0,"yx":0.0,"yy":1.0,"tx":200.0,"ty":300.0},"local_bounds":{"min":{"x":0.0,"y":0.0},"max":{"x":140.0,"y":90.0}},"visible":true,"locked":false,"payload":{"kind":"rectangle","shape":"rectangle","sides":5.0,"stroke_color":{"red":1.0,"green":1.0,"blue":1.0,"alpha":1.0},"fill_color":{"red":1.0,"green":0.0,"blue":0.0,"alpha":0.65},"stroke_width":7.0,"corner_radius":10.0}}]"#).unwrap();
    c.document.add_object(objects.remove(0)).unwrap();
    c.document.set_active_tool(ToolKind::Pointer);
    c.document.selection.clear();
    c
}

fn full(c: &EditorController) -> CanvasState {
    let document = c.presentation_document();
    CanvasState {
        dim_amount: 0.25,
        notice: Some("Ready".into()),
        undimmed_regions: c.presentation_undimmed_regions(&document),
        regions: document.capture_regions,
        objects: document.scene_objects,
        selected_regions: document.selection.region_ids,
        selected_objects: document.selection.object_ids,
        padded_regions: vec![],
        export_scale_120: 120,
        editing_object: c.editing_object(),
        rotating_objects: c.rotating_objects(),
        object_marquee: c.presentation_chrome().object_marquee,
    }
}

fn update(
    c: &EditorController,
    sender: &mut SceneSender,
    current: &mut Option<CanvasState>,
) -> bool {
    let mut bytes = Vec::new();
    let fast = match c.borrowed_presentation_objects() {
        Some(objects) => sender
            .try_send_metadata(
                objects,
                || c.presentation_metadata(0.25, Some("Ready".into())),
                |control| serde_json::to_writer(&mut bytes, control).map_err(|e| e.to_string()),
            )
            .unwrap(),
        None => false,
    };
    if !fast {
        sender
            .send(full(c), |control| {
                serde_json::to_writer(&mut bytes, control).map_err(|e| e.to_string())
            })
            .unwrap();
    }
    match serde_json::from_slice(&bytes).unwrap() {
        EditorControl::CanvasState { state } => *current = Some(*state),
        EditorControl::CanvasDelta { delta } => {
            delta.apply_to(current.as_mut().unwrap()).unwrap();
        }
        _ => panic!("unexpected scene message"),
    }
    fast
}

#[test]
fn selection_and_marquee_use_metadata_and_reconstruct_the_full_scene() {
    let mut c = controller();
    let mut sender = SceneSender::default();
    let mut current = None;
    assert!(!update(&c, &mut sender, &mut current));
    assert_eq!(
        c.select_all_objects().unwrap(),
        ControllerAction::MetadataRedraw
    );
    assert!(update(&c, &mut sender, &mut current));
    assert_eq!(
        serde_json::to_value(&current).unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
    c.document.selection.clear();
    c.pointer_press(Point::new(800., 300.)).unwrap();
    assert_eq!(
        c.pointer_motion(Point::new(1000., 500.)).unwrap(),
        ControllerAction::MetadataRedraw
    );
    assert!(update(&c, &mut sender, &mut current));
    assert_eq!(
        current.as_ref().unwrap().object_marquee,
        Some(Rect::from_xywh(800., 300., 200., 200.).unwrap())
    );
    assert_eq!(
        serde_json::to_value(&current).unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
    c.pointer_release(Point::new(1000., 500.)).unwrap();
    assert!(update(&c, &mut sender, &mut current));
    assert!(current.as_ref().unwrap().object_marquee.is_none());
}

#[test]
fn object_preview_edits_and_history_cannot_be_misclassified_as_metadata() {
    let mut c = controller();
    let mut sender = SceneSender::default();
    let mut current = None;
    update(&c, &mut sender, &mut current);
    c.pointer_press(Point::new(260., 340.)).unwrap();
    c.pointer_motion(Point::new(330., 370.)).unwrap();
    assert!(c.borrowed_presentation_objects().is_none());
    assert!(!update(&c, &mut sender, &mut current));
    assert_eq!(
        serde_json::to_value(&current).unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
    c.pointer_release(Point::new(330., 370.)).unwrap();
    update(&c, &mut sender, &mut current);
    c.undo().unwrap();
    assert!(!update(&c, &mut sender, &mut current));
    assert_eq!(
        serde_json::to_value(&current).unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
    c.redo().unwrap();
    assert!(!update(&c, &mut sender, &mut current));
    assert_eq!(
        serde_json::to_value(current).unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
}

#[test]
fn region_preview_borrows_objects_but_pending_strokes_do_not() {
    let mut c = controller();
    c.document.set_active_tool(ToolKind::Region);
    c.pointer_press(Point::new(-600., 200.)).unwrap();
    c.pointer_motion(Point::new(-300., 500.)).unwrap();
    assert!(c.borrowed_presentation_objects().is_some());
    let metadata = c.presentation_metadata(0.25, None);
    assert_eq!(metadata.regions.len(), 1);
    assert_eq!(
        metadata.regions[0].rect,
        Rect::from_xywh(-600., 200., 300., 300.).unwrap()
    );
    assert_eq!(metadata.undimmed_regions, vec![metadata.regions[0].rect]);
    c.pointer_release(Point::new(-300., 500.)).unwrap();
    assert_eq!(
        serde_json::to_value(
            c.presentation_metadata(0.25, Some("Ready".into()))
                .into_state(c.document.scene_objects.clone())
        )
        .unwrap(),
        serde_json::to_value(full(&c)).unwrap()
    );
    c.document.set_active_tool(ToolKind::Pencil);
    c.pointer_press(Point::new(300., 500.)).unwrap();
    c.pointer_motion(Point::new(500., 550.)).unwrap();
    assert!(c.borrowed_presentation_objects().is_none());
    assert_eq!(full(&c).objects.len(), c.document.scene_objects.len() + 1);
}
