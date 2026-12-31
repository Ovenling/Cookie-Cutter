//! Ordered updates to existing scene objects, with complete presentation metadata.

use crate::CanvasState;
use cookie_cutter_core::{CaptureRegion, GlobalLogical, ObjectId, Rect, RegionId, SceneObject};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Complete presentation state apart from the retained, ordered object list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasMetadata {
    pub dim_amount: f64,
    pub notice: Option<String>,
    pub regions: Vec<CaptureRegion>,
    pub undimmed_regions: Vec<Rect<GlobalLogical>>,
    pub padded_regions: Vec<Rect<GlobalLogical>>,
    pub export_scale_120: u32,
    pub selected_regions: Vec<RegionId>,
    pub selected_objects: Vec<ObjectId>,
    pub rotating_objects: bool,
    pub editing_object: Option<ObjectId>,
    pub object_marquee: Option<Rect<GlobalLogical>>,
}

impl CanvasMetadata {
    #[must_use]
    pub fn split(state: CanvasState) -> (Self, Vec<SceneObject>) {
        // Exhaustive destructuring keeps new scene fields from silently getting
        // lost in incremental messages.
        let CanvasState {
            dim_amount,
            notice,
            regions,
            undimmed_regions,
            padded_regions,
            export_scale_120,
            objects,
            selected_regions,
            selected_objects,
            rotating_objects,
            editing_object,
            object_marquee,
        } = state;
        (
            Self {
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
            },
            objects,
        )
    }

    #[must_use]
    pub fn into_state(self, objects: Vec<SceneObject>) -> CanvasState {
        let Self {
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
        } = self;
        CanvasState {
            dim_amount,
            notice,
            regions,
            undimmed_regions,
            padded_regions,
            export_scale_120,
            objects,
            selected_regions,
            selected_objects,
            rotating_objects,
            editing_object,
            object_marquee,
        }
    }
}

/// Replacements of existing objects; membership and stacking order stay intact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasDelta {
    pub metadata: CanvasMetadata,
    pub objects: Vec<SceneObject>,
}

impl CanvasDelta {
    /// Apply an ordered-stream update and report whether rendered objects changed.
    ///
    /// # Errors
    /// Unknown or duplicate object IDs reject the entire update without changing
    /// the scene, including its metadata.
    pub fn apply_to(self, state: &mut CanvasState) -> Result<bool, String> {
        let mut changed = false;
        if !self.objects.is_empty() {
            let mut index = HashMap::with_capacity(state.objects.len());
            for (position, object) in state.objects.iter().enumerate() {
                if index.insert(object.id, position).is_some() {
                    return Err("scene contains duplicate object IDs".into());
                }
            }
            let mut seen = HashSet::with_capacity(self.objects.len());
            let mut positions = Vec::with_capacity(self.objects.len());
            for object in &self.objects {
                if !seen.insert(object.id) {
                    return Err("scene delta contains duplicate object IDs".into());
                }
                positions.push(
                    *index
                        .get(&object.id)
                        .ok_or("scene delta names an unknown object")?,
                );
            }
            // Validate all replacements before touching either objects or metadata.
            for (position, object) in positions.into_iter().zip(self.objects) {
                changed |= state.objects[position] != object;
                state.objects[position] = object;
            }
        }
        *state = self.metadata.into_state(std::mem::take(&mut state.objects));
        Ok(changed)
    }
}

pub const MAX_FREEHAND_SAMPLES: usize = 8_192;

/// Updates to the last object in the ordered scene during a pen drag.
/// The final commit always uses an ordinary scene update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrokeTail {
    pub metadata: CanvasMetadata,
    pub object: SceneObject,
    pub previous_len: usize,
    pub keep: usize,
}

fn samples(object: &mut SceneObject) -> Option<&mut Vec<cookie_cutter_core::scene::StrokeSample>> {
    use cookie_cutter_core::scene::SceneObjectPayload;
    match &mut object.payload {
        SceneObjectPayload::Brush(b) => Some(&mut b.samples),
        SceneObjectPayload::Pencil(p) => Some(&mut p.samples),
        SceneObjectPayload::Eraser { samples, .. } => Some(samples),
        _ => None,
    }
}

impl StrokeTail {
    /// Keep the shared sample prefix while replacing all other object fields.
    pub fn encode(
        previous: &SceneObject,
        next: &SceneObject,
        metadata: CanvasMetadata,
    ) -> Option<Self> {
        use cookie_cutter_core::scene::SceneObjectPayload;
        if previous.id != next.id || previous.kind() != next.kind() {
            return None;
        }
        let old = match &previous.payload {
            SceneObjectPayload::Brush(b) => &b.samples,
            SceneObjectPayload::Pencil(p) => &p.samples,
            SceneObjectPayload::Eraser { samples, .. } => samples,
            _ => return None,
        };
        let mut object = next.clone();
        let new = samples(&mut object)?;
        let keep = old
            .iter()
            .zip(new.iter())
            .take_while(|(a, b)| a == b)
            .count();
        new.drain(..keep);
        Some(Self {
            metadata,
            object,
            previous_len: old.len(),
            keep,
        })
    }

    /// # Errors
    /// Reject a stale or oversized update before changing the retained scene.
    pub fn apply_to(mut self, state: &mut CanvasState) -> Result<(), String> {
        let last = state
            .objects
            .last_mut()
            .ok_or("stroke without a scene object")?;
        if last.id != self.object.id || last.kind() != self.object.kind() {
            return Err("stroke identity changed".into());
        }
        let old = samples(last).ok_or("invalid stroke target")?;
        let tail = samples(&mut self.object).ok_or("invalid stroke update")?;
        if self.previous_len != old.len()
            || self.keep > old.len()
            || !(1..=MAX_FREEHAND_SAMPLES).contains(&self.keep.saturating_add(tail.len()))
        {
            return Err("invalid stroke prefix or length".into());
        }
        old.truncate(self.keep);
        old.append(tail);
        std::mem::swap(old, tail);
        *last = self.object;
        *state = self.metadata.into_state(std::mem::take(&mut state.objects));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CanvasState, EditorControl};
    use cookie_cutter_core::{CaptureRegion, Rect, SceneObject};

    fn object(id: u32) -> SceneObject {
        serde_json::from_value(serde_json::json!({
            "id":format!("00000000-0000-0000-0000-{id:012}"),
            "transform":{"xx":1.,"xy":0.,"yx":0.,"yy":1.,"tx":f64::from(id)*20.,"ty":0.},
            "local_bounds":{"min":{"x":0.,"y":0.},"max":{"x":10.,"y":10.}},
            "visible":true,"locked":false,"payload":{"kind":"rectangle","shape":"rectangle",
            "sides":5.,"stroke_color":{"red":1.,"green":0.,"blue":0.,"alpha":1.},
            "fill_color":{"red":0.,"green":0.,"blue":1.,"alpha":0.5},"stroke_width":2.,"corner_radius":1.}
        })).unwrap()
    }

    fn scene() -> CanvasState {
        CanvasState {
            dim_amount: 0.25,
            notice: Some("before".into()),
            regions: vec![],
            undimmed_regions: vec![],
            padded_regions: vec![],
            export_scale_120: 120,
            objects: vec![object(1), object(2)],
            selected_regions: vec![],
            selected_objects: vec![],
            rotating_objects: false,
            editing_object: None,
            object_marquee: None,
        }
    }

    #[test]
    fn eraser_tail_keeps_pressure_and_mask_parameters() {
        use cookie_cutter_core::{
            Point,
            scene::{SceneObjectPayload, StrokeSample},
        };
        let mut state = scene();
        let sample = |x| StrokeSample {
            position: Point::new(x, 12.),
            pressure: 0.75,
            opacity: 0.25,
        };
        state.objects[1].payload = SceneObjectPayload::Eraser {
            samples: vec![sample(2.), sample(3.)],
            width: 12.,
            hardness: 0.4,
        };
        let mut next = state.clone();
        samples(&mut next.objects[1]).unwrap().push(sample(8.));
        let (metadata, objects) = CanvasMetadata::split(next);
        let update = StrokeTail::encode(&state.objects[1], &objects[1], metadata).unwrap();
        assert_eq!(update.keep, 2);
        update.apply_to(&mut state).unwrap();
        assert_eq!(state.objects, objects);
    }

    #[test]
    fn stroke_tail_replaces_decimated_points_and_rejects_stale_lengths() {
        use cookie_cutter_core::{
            Point,
            scene::{BrushObject, Rgba, SceneObjectPayload, StrokeSample},
        };
        let mut state = scene();
        let sample = |x| StrokeSample {
            position: Point::new(x, 5.),
            pressure: 1.,
            opacity: 1.,
        };
        state.objects[1].payload = SceneObjectPayload::Brush(BrushObject {
            samples: (0..4096).map(|x| sample(f64::from(x))).collect(),
            size: 12.,
            hardness: 0.5,
            color: Rgba::RED,
        });
        let mut next = state.clone();
        next.notice = None;
        let points = samples(&mut next.objects[1]).unwrap();
        points.pop();
        points.extend([sample(10.), sample(12.)]);
        let (metadata, objects) = CanvasMetadata::split(next.clone());
        let tail = StrokeTail::encode(&state.objects[1], &objects[1], metadata).unwrap();
        assert_eq!(tail.keep, 4095);
        let bytes = serde_json::to_vec(&tail).unwrap();
        assert!(bytes.len() < 2048);
        serde_json::from_slice::<StrokeTail>(&bytes)
            .unwrap()
            .apply_to(&mut state)
            .unwrap();
        assert_eq!(state.objects, next.objects);
        assert_eq!(state.notice, None);
        assert!(tail.apply_to(&mut state).is_err());
        assert_eq!(state.objects, next.objects);
        let mut decimated = next.clone();
        let points = samples(&mut decimated.objects[1]).unwrap();
        *points = points.iter().step_by(2).copied().collect();
        let (metadata, objects) = CanvasMetadata::split(decimated);
        StrokeTail::encode(&state.objects[1], &objects[1], metadata)
            .unwrap()
            .apply_to(&mut state)
            .unwrap();
        assert_eq!(state.objects, objects);
    }

    #[test]
    fn delta_roundtrip_replaces_named_objects_and_preserves_all_metadata() {
        let mut actual = scene();
        let mut expected = actual.clone();
        expected.objects[1].transform.tx = -42.5;
        expected.objects[1].visible = false;
        expected.objects[1].locked = true;
        expected.dim_amount = 0.75;
        expected.notice = Some("changed".into());
        expected
            .regions
            .push(CaptureRegion::new(Rect::from_xywh(-100., 20., 80., 60.).unwrap()).unwrap());
        expected
            .undimmed_regions
            .push(Rect::from_xywh(-100., 20., 80., 60.).unwrap());
        expected
            .padded_regions
            .push(Rect::from_xywh(-105., 15., 90., 70.).unwrap());
        expected.export_scale_120 = 180;
        expected.selected_regions.push(expected.regions[0].id);
        expected.selected_objects.push(expected.objects[1].id);
        expected.rotating_objects = true;
        expected.editing_object = Some(expected.objects[0].id);
        expected.object_marquee = Some(Rect::from_xywh(-50., 10., 25., 20.).unwrap());
        let (metadata, _) = CanvasMetadata::split(expected.clone());
        let control = EditorControl::CanvasDelta {
            delta: Box::new(CanvasDelta {
                metadata,
                objects: vec![expected.objects[1].clone()],
            }),
        };
        let bytes = serde_json::to_vec(&control).unwrap();
        let EditorControl::CanvasDelta { delta } = serde_json::from_slice(&bytes).unwrap() else {
            panic!()
        };
        assert!(delta.apply_to(&mut actual).unwrap());
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );

        expected.notice = None;
        expected.selected_regions.clear();
        expected.selected_objects.clear();
        expected.editing_object = None;
        let (metadata, _) = CanvasMetadata::split(expected.clone());
        assert!(
            !CanvasDelta {
                metadata,
                objects: vec![]
            }
            .apply_to(&mut actual)
            .unwrap()
        );
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    #[test]
    fn invalid_object_updates_leave_objects_and_metadata_untouched() {
        for duplicate in [false, true] {
            let mut actual = scene();
            let before = serde_json::to_vec(&actual).unwrap();
            let mut changed = actual.objects[0].clone();
            changed.transform.tx = 900.;
            let (mut metadata, _) = CanvasMetadata::split(actual.clone());
            metadata.notice = Some("must not apply".into());
            let second = if duplicate {
                changed.clone()
            } else {
                object(99)
            };
            assert!(
                CanvasDelta {
                    metadata,
                    objects: vec![changed, second]
                }
                .apply_to(&mut actual)
                .is_err()
            );
            assert_eq!(serde_json::to_vec(&actual).unwrap(), before);
        }
        let mut actual = scene();
        actual.objects[1].id = actual.objects[0].id;
        let before = serde_json::to_vec(&actual).unwrap();
        let (metadata, _) = CanvasMetadata::split(actual.clone());
        let changed = actual.objects[0].clone();
        assert!(
            CanvasDelta {
                metadata,
                objects: vec![changed]
            }
            .apply_to(&mut actual)
            .is_err()
        );
        assert_eq!(serde_json::to_vec(&actual).unwrap(), before);
    }
}
