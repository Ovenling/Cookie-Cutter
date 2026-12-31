//! Bounded, capture-local cache for incremental scene messages.

use cookie_cutter_core::SceneObject;
use cookie_cutter_editor_protocol::{CanvasDelta, CanvasMetadata, CanvasState, EditorControl};
use std::collections::HashSet;

/// This semantic cache is separate from the image budget and is dropped with
/// the capture's presentation process. Large scenes retain the full wire path.
const MAXIMUM_CACHED_OBJECT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct SceneSender {
    previous: Option<Vec<SceneObject>>,
    maximum_bytes: u64,
}

impl Default for SceneSender {
    fn default() -> Self {
        Self::new(MAXIMUM_CACHED_OBJECT_BYTES)
    }
}

impl SceneSender {
    fn new(maximum_bytes: u64) -> Self {
        Self {
            previous: None,
            maximum_bytes,
        }
    }

    /// A hint only chooses this attempted fast path. Exact borrowed comparison
    /// proves the objects match the last successful send before metadata is built.
    /// Object/preview edits and an unavailable cache retain the full path.
    pub(super) fn try_send_metadata(
        &mut self,
        objects: &[SceneObject],
        metadata: impl FnOnce() -> CanvasMetadata,
        write: impl FnOnce(&EditorControl) -> Result<(), String>,
    ) -> Result<bool, String> {
        if self.previous.as_deref() != Some(objects) {
            return Ok(false);
        }
        write(&EditorControl::CanvasDelta {
            delta: Box::new(CanvasDelta {
                metadata: metadata(),
                objects: Vec::new(),
            }),
        })?;
        Ok(true)
    }

    pub(super) fn send_stroke(
        &mut self,
        state: CanvasState,
        write: impl FnOnce(&EditorControl) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some((old, rest)) = self.previous.as_deref().and_then(|o| o.split_last())
            && let Some((next, others)) = state.objects.split_last()
            && matches!(
                next.payload,
                cookie_cutter_core::scene::SceneObjectPayload::Brush(_)
                    | cookie_cutter_core::scene::SceneObjectPayload::Pencil(_)
                    | cookie_cutter_core::scene::SceneObjectPayload::Eraser { .. }
            )
            && rest == others
            && old.id == next.id
            && old.kind() == next.kind()
            && retained_bytes(&state.objects).is_some_and(|bytes| bytes <= self.maximum_bytes)
        {
            let (metadata, objects) = CanvasMetadata::split(state);
            let update = cookie_cutter_editor_protocol::scene_delta::StrokeTail::encode(
                old,
                objects.last().unwrap(),
                metadata,
            )
            .ok_or("active stroke missing from presentation")?;
            write(&EditorControl::StrokeTail {
                update: Box::new(update),
            })?;
            self.previous = Some(objects);
            return Ok(());
        }
        self.send(state, write)
    }

    pub(super) fn send(
        &mut self,
        state: CanvasState,
        write: impl FnOnce(&EditorControl) -> Result<(), String>,
    ) -> Result<(), String> {
        let fits = self.maximum_bytes > 0
            && retained_bytes(&state.objects).is_some_and(|bytes| bytes <= self.maximum_bytes);
        let same_order = self.previous.as_ref().is_some_and(|previous| {
            previous.len() == state.objects.len()
                && previous
                    .iter()
                    .zip(&state.objects)
                    .all(|(old, new)| old.id == new.id)
        });
        // A matching cached order already proves uniqueness. Full snapshots
        // with ambiguous IDs remain supported, but cannot seed the delta cache.
        let cacheable = fits
            && (same_order || {
                let mut ids = HashSet::with_capacity(state.objects.len());
                state.objects.iter().all(|object| ids.insert(object.id))
            });
        if cacheable && same_order {
            let changed: Vec<_> = self
                .previous
                .as_ref()
                .expect("matching cached order")
                .iter()
                .zip(&state.objects)
                .filter_map(|(old, new)| (old != new).then_some(new))
                .collect();
            // A full replacement (including an empty scene) is cheaper as a
            // full message and does not need a temporary clone of every object.
            if changed.len() < state.objects.len() {
                let changed = changed.into_iter().cloned().collect();
                let (metadata, objects) = CanvasMetadata::split(state);
                write(&EditorControl::CanvasDelta {
                    delta: Box::new(CanvasDelta {
                        metadata,
                        objects: changed,
                    }),
                })?;
                self.previous = Some(objects);
                return Ok(());
            }
        }
        let control = EditorControl::CanvasState {
            state: Box::new(state),
        };
        write(&control)?;
        let EditorControl::CanvasState { state } = control else {
            unreachable!()
        };
        self.previous = cacheable.then_some(state.objects);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn cached_bytes(&self) -> u64 {
        self.previous.as_ref().and_then(retained_bytes).unwrap_or(0)
    }
}

fn retained_bytes(objects: &Vec<SceneObject>) -> Option<u64> {
    let inline = u64::try_from(size_of::<SceneObject>()).ok()?;
    let allocation = u64::try_from(objects.capacity())
        .ok()?
        .checked_mul(inline)?;
    objects.iter().try_fold(allocation, |total, object| {
        total.checked_add(object.retained_memory_bytes().ok()?.checked_sub(inline)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_editor_protocol::{CanvasState, EditorControl};

    fn scene() -> CanvasState {
        serde_json::from_value(serde_json::json!({"dim_amount":0.25,"notice":"first",
            "padded_regions":[],"export_scale_120":120,"rotating_objects":false,"editing_object":null,
            "regions":[],"undimmed_regions":[],"objects":(1..=3).map(|id|serde_json::json!({
            "id":format!("00000000-0000-0000-0000-{id:012}"),
            "transform":{"xx":1.,"xy":0.,"yx":0.,"yy":1.,"tx":f64::from(id)*20.,"ty":0.},
            "local_bounds":{"min":{"x":0.,"y":0.},"max":{"x":10.,"y":10.}},
            "visible":true,"locked":false,"payload":{"kind":"rectangle","shape":"rectangle",
            "sides":5.,"stroke_color":{"red":1.,"green":0.,"blue":0.,"alpha":1.},
            "fill_color":{"red":0.,"green":0.,"blue":1.,"alpha":0.5},"stroke_width":2.,"corner_radius":1.}
            })).collect::<Vec<_>>(),"selected_regions":[],"selected_objects":[],"object_marquee":null})).unwrap()
    }

    fn send(sender: &mut SceneSender, state: CanvasState) -> EditorControl {
        let mut bytes = Vec::new();
        sender
            .send(state, |control| {
                serde_json::to_writer(&mut bytes, control).map_err(|e| e.to_string())
            })
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn accept(current: &mut Option<CanvasState>, control: EditorControl) {
        match control {
            EditorControl::CanvasState { state } => *current = Some(*state),
            EditorControl::CanvasDelta { delta } => {
                delta.apply_to(current.as_mut().unwrap()).unwrap();
            }
            _ => panic!("unexpected scene control"),
        }
    }

    #[test]
    fn changed_objects_and_selection_reconstruct_the_complete_scene() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        let first = send(&mut sender, next.clone());
        assert!(matches!(first, EditorControl::CanvasState { .. }));
        accept(&mut current, first);
        next.objects[1].transform.tx = 100.;
        next.objects[1].visible = false;
        let update = send(&mut sender, next.clone());
        let EditorControl::CanvasDelta { delta } = &update else {
            panic!("expected changed-object delta")
        };
        assert_eq!(delta.objects.len(), 1);
        assert_eq!(delta.objects[0], next.objects[1]);
        accept(&mut current, update);
        assert_eq!(
            serde_json::to_value(&current).unwrap(),
            serde_json::to_value(&next).unwrap()
        );
        next.selected_objects = vec![next.objects[0].id];
        next.notice = None;
        let update = send(&mut sender, next.clone());
        let EditorControl::CanvasDelta { delta } = &update else {
            panic!("expected metadata delta")
        };
        assert!(delta.objects.is_empty());
        accept(&mut current, update);
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
    }

    #[test]
    fn metadata_only_send_reconstructs_the_scene_without_object_replacements() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        accept(&mut current, send(&mut sender, next.clone()));
        next.selected_objects = vec![next.objects[1].id];
        next.notice = Some("Changed selection".into());
        let expected = serde_json::to_value(&next).unwrap();
        let (metadata, objects) = CanvasMetadata::split(next);
        let mut bytes = Vec::new();
        assert!(
            sender
                .try_send_metadata(
                    &objects,
                    || metadata,
                    |control| {
                        serde_json::to_writer(&mut bytes, control).map_err(|e| e.to_string())
                    }
                )
                .unwrap()
        );
        let control: EditorControl = serde_json::from_slice(&bytes).unwrap();
        let EditorControl::CanvasDelta { delta } = &control else {
            panic!("metadata must use a delta")
        };
        assert!(delta.objects.is_empty());
        accept(&mut current, control);
        assert_eq!(serde_json::to_value(current).unwrap(), expected);
    }

    #[test]
    fn metadata_hint_cannot_hide_an_object_change_or_bypass_initialization() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        assert!(
            !sender
                .try_send_metadata(
                    &next.objects,
                    || panic!("no cache"),
                    |_| panic!("no initial scene")
                )
                .unwrap()
        );
        accept(&mut current, send(&mut sender, next.clone()));
        next.objects[2].transform.tx += 80.;
        assert!(
            !sender
                .try_send_metadata(
                    &next.objects,
                    || panic!("objects changed"),
                    |_| panic!("must fall back")
                )
                .unwrap()
        );
        accept(&mut current, send(&mut sender, next.clone()));
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
        let mut sender = SceneSender::new(1);
        let next = scene();
        let _ = send(&mut sender, next.clone());
        assert!(
            !sender
                .try_send_metadata(
                    &next.objects,
                    || panic!("cache unavailable"),
                    |_| panic!("must fall back")
                )
                .unwrap()
        );
    }

    #[test]
    fn failed_metadata_write_preserves_the_last_successful_objects() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        accept(&mut current, send(&mut sender, next.clone()));
        next.notice = None;
        let metadata = CanvasMetadata::split(next.clone()).0;
        assert!(
            sender
                .try_send_metadata(
                    &next.objects,
                    || metadata,
                    |_| Err("fixture write failed".into())
                )
                .is_err()
        );
        next.objects[0].transform.tx += 80.;
        accept(&mut current, send(&mut sender, next.clone()));
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
    }

    #[test]
    fn membership_order_and_complete_replacement_fall_back_to_full_scenes() {
        let mut sender = SceneSender::default();
        let mut next = scene();
        let _ = send(&mut sender, next.clone());
        next.objects.remove(1);
        assert!(matches!(
            send(&mut sender, next.clone()),
            EditorControl::CanvasState { .. }
        ));
        next.objects.reverse();
        assert!(matches!(
            send(&mut sender, next.clone()),
            EditorControl::CanvasState { .. }
        ));
        next.objects.push(scene().objects[1].clone());
        assert!(matches!(
            send(&mut sender, next.clone()),
            EditorControl::CanvasState { .. }
        ));
        for object in &mut next.objects {
            object.transform.tx += 8.;
        }
        assert!(matches!(
            send(&mut sender, next),
            EditorControl::CanvasState { .. }
        ));
    }

    #[test]
    fn failed_writes_do_not_advance_the_successful_scene_cache() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        accept(&mut current, send(&mut sender, next.clone()));
        next.objects[1].transform.ty = 200.;
        assert!(
            sender
                .send(next.clone(), |_| Err("fixture write failed".into()))
                .is_err()
        );
        accept(&mut current, send(&mut sender, next.clone()));
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
    }

    #[test]
    fn unavailable_or_oversized_cache_keeps_sending_complete_scenes() {
        for limit in [0, 1] {
            let mut sender = SceneSender::new(limit);
            let mut next = scene();
            assert!(matches!(
                send(&mut sender, next.clone()),
                EditorControl::CanvasState { .. }
            ));
            next.objects[0].transform.tx += 8.;
            let EditorControl::CanvasState { state } = send(&mut sender, next.clone()) else {
                panic!()
            };
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::to_value(next).unwrap()
            );
        }
        let mut sender = SceneSender::default();
        let mut next = scene();
        next.objects[1].id = next.objects[0].id;
        assert!(matches!(
            send(&mut sender, next.clone()),
            EditorControl::CanvasState { .. }
        ));
        next.objects[0].transform.tx += 8.;
        assert!(matches!(
            send(&mut sender, next),
            EditorControl::CanvasState { .. }
        ));
    }

    #[test]
    fn payload_and_eraser_edits_reconstruct_in_place() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        accept(&mut current, send(&mut sender, next.clone()));
        let mut object = serde_json::to_value(&next.objects[1]).unwrap();
        object["payload"] = serde_json::json!({
            "kind":"eraser", "samples":[{"position":{"x":3.,"y":4.},"pressure":0.5,"opacity":0.75}],
            "width":8.,"hardness":0.4,
        });
        next.objects[1] = serde_json::from_value(object.clone()).unwrap();
        for width in [8., 14.] {
            object["payload"]["width"] = serde_json::json!(width);
            next.objects[1] = serde_json::from_value(object.clone()).unwrap();
            let update = send(&mut sender, next.clone());
            assert!(matches!(update, EditorControl::CanvasDelta { .. }));
            accept(&mut current, update);
            assert_eq!(
                serde_json::to_value(&current).unwrap(),
                serde_json::to_value(&next).unwrap()
            );
        }
        let mut object = serde_json::to_value(&next.objects[0]).unwrap();
        object["payload"]["fill_color"]["alpha"] = serde_json::json!(0.25);
        next.objects[0] = serde_json::from_value(object).unwrap();
        accept(&mut current, send(&mut sender, next.clone()));
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
    }

    #[test]
    fn capacity_limit_discards_cache_and_recovers_through_a_full_scene() {
        let mut next = scene();
        let limit = retained_bytes(&next.objects).unwrap();
        let mut sender = SceneSender::new(limit);
        let _ = send(&mut sender, next.clone());
        assert_eq!(sender.cached_bytes(), limit);
        next.objects.reserve_exact(100);
        assert!(matches!(
            send(&mut sender, next),
            EditorControl::CanvasState { .. }
        ));
        assert_eq!(sender.cached_bytes(), 0);
        let mut next = scene();
        assert!(matches!(
            send(&mut sender, next.clone()),
            EditorControl::CanvasState { .. }
        ));
        next.selected_objects.push(next.objects[0].id);
        assert!(matches!(
            send(&mut sender, next),
            EditorControl::CanvasDelta { .. }
        ));
        assert_eq!(sender.cached_bytes(), limit);
    }

    #[test]
    fn failed_full_send_keeps_the_last_successful_topology() {
        let mut sender = SceneSender::default();
        let mut current = None;
        let mut next = scene();
        accept(&mut current, send(&mut sender, next.clone()));
        let mut removed = next.clone();
        removed.objects.remove(0);
        assert!(
            sender
                .send(removed, |_| Err("fixture write failed".into()))
                .is_err()
        );
        next.objects[0].transform.tx += 8.;
        let update = send(&mut sender, next.clone());
        assert!(matches!(update, EditorControl::CanvasDelta { .. }));
        accept(&mut current, update);
        assert_eq!(
            serde_json::to_value(current).unwrap(),
            serde_json::to_value(next).unwrap()
        );
    }
}
