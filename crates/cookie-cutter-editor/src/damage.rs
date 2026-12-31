//! Conservative canvas invalidation; uncertain or shared changes redraw all outputs.
use cookie_cutter_core::{GlobalLogical, Point, Rect, SceneObject, scene::SceneObjectPayload};
use cookie_cutter_editor_protocol::{
    CanvasDelta, CanvasMetadata, CanvasState, CanvasStrokeSegment,
};

pub enum Damage {
    All,
    Bounds(Vec<Rect<GlobalLogical>>),
}
impl Damage {
    pub fn delta(
        scene: &CanvasState,
        delta: &CanvasDelta,
        strokes: &[CanvasStrokeSegment],
    ) -> Self {
        if !metadata_matches(&delta.metadata, scene) {
            return Self::All;
        }
        let mut damage = Self::Bounds(Vec::new());
        for next in &delta.objects {
            let Some(previous) = scene.objects.iter().find(|o| o.id == next.id) else {
                // The receiver will reject unknown IDs before applying the update.
                return Self::All;
            };
            if previous == next {
                continue;
            }
            if global_effect(previous) || global_effect(next) || scene.editing_object.is_some() {
                return Self::All;
            }
            if scene.selected_objects.contains(&next.id)
                && (scene.selected_objects.len() != 1 || !translation_only(previous, next))
            {
                // Selected payloads drive every mirrored toolbar. Group chrome
                // can span outputs between objects, outside either object's tile.
                return Self::All;
            }
            for object in [previous, next] {
                if object.visible {
                    damage.add(crate::content::annotation_bounds(object));
                }
            }
        }
        // Semantic updates clear these segments even when their objects and
        // metadata are unchanged. Their old pixels can be on another monitor.
        for segment in strokes {
            damage.add(stroke_bounds(segment));
        }
        damage
    }

    // StrokeTail stores a retained prefix and only the replacement suffix.
    // Redraw both the removed and the new segments, including the join. A
    // decimation or style/metadata change can affect the entire stroke.
    pub fn tail(
        scene: &CanvasState,
        update: &cookie_cutter_editor_protocol::scene_delta::StrokeTail,
    ) -> Self {
        let Some(old) = scene.objects.last() else {
            return Self::All;
        };
        let new = &update.object;
        if !metadata_matches(&update.metadata, scene)
            || !scene.selected_objects.is_empty()
            || scene.editing_object.is_some()
            || old.id != new.id
            || old.transform != new.transform
            || old.visible != new.visible
            || old.locked != new.locked
            || update.keep == 0
        {
            return Self::All;
        }
        let (before, after, width) = match (&old.payload, &new.payload) {
            (SceneObjectPayload::Brush(a), SceneObjectPayload::Brush(b))
                if a.size == b.size && a.color == b.color && a.hardness == b.hardness =>
            {
                (&a.samples, &b.samples, a.size)
            }
            (SceneObjectPayload::Pencil(a), SceneObjectPayload::Pencil(b))
                if a.width == b.width
                    && a.color == b.color
                    && a.smoothing == b.smoothing
                    && a.cap == b.cap =>
            {
                (&a.samples, &b.samples, a.width)
            }
            _ => return Self::All,
        };
        let Some(tail) = before.get(update.keep - 1..) else {
            return Self::All;
        };
        let mut points = tail
            .iter()
            .chain(after)
            .map(|s| new.transform.transform_point(s.position));
        let Some(first) = points.next() else {
            return Self::All;
        };
        let mut area = Rect {
            min: first,
            max: first,
        };
        for p in points {
            area.min.x = area.min.x.min(p.x);
            area.min.y = area.min.y.min(p.y);
            area.max.x = area.max.x.max(p.x);
            area.max.y = area.max.y.max(p.y);
        }
        let mut damage = Self::Bounds(Vec::new());
        damage.add(expanded(area, width.max(1.) + 4.));
        damage
    }

    pub fn stroke(segment: &CanvasStrokeSegment) -> Self {
        let mut damage = Self::Bounds(Vec::new());
        damage.add(stroke_bounds(segment));
        damage
    }

    fn add(&mut self, bounds: Rect<GlobalLogical>) {
        if !finite(bounds) {
            *self = Self::All;
        } else if let Self::Bounds(regions) = self {
            regions.push(bounds);
        }
    }

    pub fn affects(&self, document: Option<Rect<GlobalLogical>>, canvas_size: [u32; 2]) -> bool {
        let Self::Bounds(regions) = self else {
            return true;
        };
        let Some(document) = document else {
            return false;
        };
        if canvas_size.contains(&0) || document.is_empty() || !finite(document) {
            return true;
        }
        // Selection handles and antialiasing are in canvas logical pixels.
        // Match fit_document_to_canvas's reduction-only mapping for imports.
        let scale = (f64::from(canvas_size[0]) / document.width())
            .min(f64::from(canvas_size[1]) / document.height())
            .min(1.);
        let fringe = 16. / scale;
        if !fringe.is_finite() {
            return true;
        }
        regions
            .iter()
            .any(|bounds| expanded(*bounds, fringe).intersects(document))
    }
}

fn finite(bounds: Rect<GlobalLogical>) -> bool {
    [bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y]
        .into_iter()
        .all(f64::is_finite)
}

fn expanded(bounds: Rect<GlobalLogical>, amount: f64) -> Rect<GlobalLogical> {
    Rect {
        min: Point::new(bounds.min.x - amount, bounds.min.y - amount),
        max: Point::new(bounds.max.x + amount, bounds.max.y + amount),
    }
}

fn stroke_bounds(segment: &CanvasStrokeSegment) -> Rect<GlobalLogical> {
    expanded(
        Rect {
            min: Point::new(
                segment.from.x.min(segment.to.x),
                segment.from.y.min(segment.to.y),
            ),
            max: Point::new(
                segment.from.x.max(segment.to.x),
                segment.from.y.max(segment.to.y),
            ),
        },
        segment.width.max(0.) / 2.,
    )
}

fn global_effect(object: &SceneObject) -> bool {
    matches!(
        object.payload,
        SceneObjectPayload::Highlight { .. }
            | SceneObjectPayload::BlurHighlight { .. }
            | SceneObjectPayload::Eraser { .. }
    )
}

fn translation_only(previous: &SceneObject, next: &SceneObject) -> bool {
    previous.payload == next.payload
        && previous.local_bounds == next.local_bounds
        && previous.visible == next.visible
        && previous.locked == next.locked
        && previous.transform.xx == next.transform.xx
        && previous.transform.xy == next.transform.xy
        && previous.transform.yx == next.transform.yx
        && previous.transform.yy == next.transform.yy
}

fn metadata_matches(metadata: &CanvasMetadata, scene: &CanvasState) -> bool {
    let CanvasMetadata {
        dim_amount,
        notice,
        regions,
        undimmed_regions,
        padded_regions,
        export_scale_120,
        selected_regions,
        selected_objects,
        rotating_objects,
        editing_object,
        object_marquee,
    } = metadata;
    *dim_amount == scene.dim_amount
        && *notice == scene.notice
        && *regions == scene.regions
        && *undimmed_regions == scene.undimmed_regions
        && *padded_regions == scene.padded_regions
        && *export_scale_120 == scene.export_scale_120
        && *selected_regions == scene.selected_regions
        && *selected_objects == scene.selected_objects
        && *rotating_objects == scene.rotating_objects
        && *editing_object == scene.editing_object
        && *object_marquee == scene.object_marquee
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::{Point, SceneObject};
    use cookie_cutter_editor_protocol::CanvasMetadata;

    fn object(x: f64) -> SceneObject {
        serde_json::from_value(serde_json::json!({
            "id":"00000000-0000-0000-0000-000000000001",
            "transform":{"xx":1.,"xy":0.,"yx":0.,"yy":1.,"tx":x,"ty":330.},
            "local_bounds":{"min":{"x":0.,"y":0.},"max":{"x":140.,"y":90.}},
            "visible":true,"locked":false,"payload":{"kind":"rectangle","shape":"rectangle",
            "sides":5.,"stroke_color":{"red":1.,"green":1.,"blue":1.,"alpha":1.},
            "fill_color":{"red":1.,"green":0.,"blue":0.,"alpha":0.65},"stroke_width":7.,"corner_radius":10.}
        })).unwrap()
    }
    fn scene() -> CanvasState {
        CanvasState {
            dim_amount: 0.,
            notice: None,
            regions: vec![],
            undimmed_regions: vec![],
            padded_regions: vec![],
            export_scale_120: 120,
            objects: vec![object(100.)],
            selected_regions: vec![],
            selected_objects: vec![],
            rotating_objects: false,
            editing_object: None,
            object_marquee: None,
        }
    }
    fn delta(state: &CanvasState, objects: Vec<SceneObject>) -> CanvasDelta {
        CanvasDelta {
            metadata: CanvasMetadata::split(state.clone()).0,
            objects,
        }
    }
    fn affected(damage: &Damage) -> [bool; 3] {
        [-1280., 0., 1280.].map(|x| {
            damage.affects(
                Some(Rect::from_xywh(x, 0., 1280., 720.).unwrap()),
                [1280, 720],
            )
        })
    }
    fn stroke(x: f64) -> CanvasStrokeSegment {
        CanvasStrokeSegment {
            from: Point::new(x, 620.),
            to: Point::new(x + 320., 620.),
            width: 14.,
            hardness: 1.,
            red: 1.,
            green: 0.,
            blue: 1.,
            alpha: 1.,
        }
    }

    #[test]
    fn stroke_tail_marks_the_join_and_both_sides_of_a_replacement() {
        use cookie_cutter_core::scene::{BrushObject, Rgba, StrokeSample};
        use cookie_cutter_editor_protocol::scene_delta::StrokeTail;
        let mut state = scene();
        let sample = |x| StrokeSample {
            position: Point::new(x, 0.),
            pressure: 1.,
            opacity: 1.,
        };
        state.objects[0].payload = SceneObjectPayload::Brush(BrushObject {
            samples: vec![sample(-800.), sample(100.), sample(1700.)],
            size: 30.,
            hardness: 0.5,
            color: Rgba::RED,
        });
        let update = |xs: &[f64]| {
            let mut edited = state.objects[0].clone();
            let SceneObjectPayload::Brush(b) = &mut edited.payload else {
                unreachable!()
            };
            b.samples = xs.iter().copied().map(sample).collect();
            StrokeTail::encode(
                &state.objects[0],
                &edited,
                CanvasMetadata::split(state.clone()).0,
            )
            .unwrap()
        };
        let mut local = update(&[-800., 100., 1700., 1800.]);
        assert_eq!(
            affected(&Damage::tail(&state, &local)),
            [false, false, true]
        );
        assert_eq!(
            affected(&Damage::tail(&state, &update(&[-800., 100., 200.]))),
            [false, true, true]
        );
        assert_eq!(
            affected(&Damage::tail(&state, &update(&[-800., 100., 1700., -900.]))),
            [true; 3]
        );
        local.metadata.notice = Some("changed".into());
        assert!(matches!(Damage::tail(&state, &local), Damage::All));
    }

    #[test]
    fn local_move_preserves_unaffected_monitors_and_toolbar_only_outputs() {
        let state = scene();
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 80.;
        let damage = Damage::delta(&state, &delta(&state, vec![moved]), &[]);
        assert_eq!(affected(&damage), [false, true, false]);
        assert!(!damage.affects(None, [1280, 720]));
    }
    #[test]
    fn a_cross_monitor_move_repaints_both_old_and_new_locations() {
        let state = scene();
        for (x, want) in [(-1100., [true, true, false]), (1500., [false, true, true])] {
            let mut moved = state.objects[0].clone();
            moved.transform.tx = x;
            assert_eq!(
                affected(&Damage::delta(&state, &delta(&state, vec![moved]), &[])),
                want
            );
        }
    }
    #[test]
    fn unchanged_delta_only_repaints_old_transient_strokes() {
        let state = scene();
        let update = delta(&state, vec![]);
        assert_eq!(
            affected(&Damage::delta(&state, &update, &[])),
            [false, false, false]
        );
        assert_eq!(
            affected(&Damage::delta(&state, &update, &[stroke(1500.)])),
            [false, false, true]
        );
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 30.;
        assert_eq!(
            affected(&Damage::delta(
                &state,
                &delta(&state, vec![moved]),
                &[stroke(1500.)]
            )),
            [false, true, true]
        );
    }
    #[test]
    fn stroke_damage_includes_antialiasing_and_crossed_outputs() {
        assert_eq!(
            affected(&Damage::stroke(&stroke(100.))),
            [false, true, false]
        );
        assert_eq!(
            affected(&Damage::stroke(&stroke(1275.))),
            [false, true, true]
        );
    }
    #[test]
    fn selected_translation_is_local_but_selected_style_updates_mirrored_toolbars() {
        let mut state = scene();
        state.selected_objects.push(state.objects[0].id);
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 30.;
        assert_eq!(
            affected(&Damage::delta(
                &state,
                &delta(&state, vec![moved.clone()]),
                &[]
            )),
            [false, true, false]
        );
        let mut value = serde_json::to_value(moved).unwrap();
        value["payload"]["stroke_width"] = serde_json::json!(12.);
        let damage = Damage::delta(
            &state,
            &delta(&state, vec![serde_json::from_value(value).unwrap()]),
            &[],
        );
        assert_eq!(affected(&damage), [true, true, true]);
        assert!(damage.affects(None, [1280, 720]));
    }
    #[test]
    fn selection_handles_cover_the_adjacent_monitor_edge() {
        let mut state = scene();
        state.objects[0].transform.tx = 4.;
        state.selected_objects.push(state.objects[0].id);
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 30.;
        assert_eq!(
            affected(&Damage::delta(&state, &delta(&state, vec![moved]), &[])),
            [true, true, false]
        );
    }
    #[test]
    fn group_selection_repaints_the_outline_between_distant_objects() {
        let mut state = scene();
        state.objects[0].transform.tx = -1100.;
        let mut second = object(1500.);
        second.id = cookie_cutter_core::ObjectId::new();
        state.objects.push(second);
        state.selected_objects = state.objects.iter().map(|o| o.id).collect();
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 30.;
        assert!(affected(&Damage::delta(&state, &delta(&state, vec![moved]), &[]))[1]);
    }
    #[test]
    fn changed_metadata_and_global_effects_keep_full_invalidation() {
        let state = scene();
        let mut update = delta(&state, vec![]);
        update.metadata.notice = Some("Saved".into());
        assert_eq!(
            affected(&Damage::delta(&state, &update, &[])),
            [true, true, true]
        );
        update.metadata.notice = None;
        update.metadata.dim_amount = 0.25;
        assert_eq!(
            affected(&Damage::delta(&state, &update, &[])),
            [true, true, true]
        );
        for payload in [
            serde_json::json!({"kind":"blur-highlight","radius":7.,"corner_radius":10.}),
            serde_json::json!({"kind":"eraser","samples":[{"position":{"x":0.,"y":0.},"pressure":1.,"opacity":1.}],"width":14.,"hardness":0.4}),
        ] {
            let mut value = serde_json::to_value(&state.objects[0]).unwrap();
            value["payload"] = payload;
            let changed = serde_json::from_value(value).unwrap();
            assert_eq!(
                affected(&Damage::delta(&state, &delta(&state, vec![changed]), &[])),
                [true, true, true]
            );
        }
    }
    #[test]
    fn fitted_and_fractional_canvases_include_screen_space_fringe() {
        let mut state = scene();
        state.objects[0].transform.tx = 1.;
        let mut moved = state.objects[0].clone();
        moved.transform.tx += 17.05;
        let damage = Damage::delta(&state, &delta(&state, vec![moved]), &[]);
        assert!(damage.affects(
            Some(Rect::from_xywh(-1000., 0., 1000., 720.).unwrap()),
            [250, 180]
        ));
        assert!(!damage.affects(
            Some(Rect::from_xywh(2500., 0., 1000., 720.).unwrap()),
            [800, 576]
        ));
    }
}
