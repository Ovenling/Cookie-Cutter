//! Shared geometry for a numbered circle with an optional tapered pointer.

use crate::{Local, Point, Rect};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StepGeometry {
    pub circle: Rect<Local>,
    pub pointer: Option<[Point<Local>; 3]>,
}

impl StepGeometry {
    pub fn new(circle: Rect<Local>, start: Option<Point<Local>>) -> Self {
        Self {
            circle,
            pointer: start.and_then(|start| pointer_triangle(circle, start)),
        }
    }

    pub fn circle_contains(self, point: Point<Local>) -> bool {
        let x =
            (point.x - self.circle.min.x.midpoint(self.circle.max.x)) / (self.circle.width() / 2.0);
        let y = (point.y - self.circle.min.y.midpoint(self.circle.max.y))
            / (self.circle.height() / 2.0);
        x.mul_add(x, y * y) <= 1.0
    }

    pub fn contains(self, point: Point<Local>) -> bool {
        self.circle_contains(point)
            || self.pointer.is_some_and(|[a, b, c]| {
                let side = |a: Point<Local>, b: Point<Local>| {
                    (point.x - b.x).mul_add(a.y - b.y, -(a.x - b.x) * (point.y - b.y))
                };
                let sides = [side(a, b), side(b, c), side(c, a)];
                !sides.iter().any(|side| *side < 0.0) || !sides.iter().any(|side| *side > 0.0)
            })
    }
}

/// Tangents make the circle and triangle one continuous silhouette. Computing
/// them in ellipse-normalized coordinates also preserves signed group resizes.
fn pointer_triangle(circle: Rect<Local>, start: Point<Local>) -> Option<[Point<Local>; 3]> {
    let center = Point::<Local>::new(
        circle.min.x.midpoint(circle.max.x),
        circle.min.y.midpoint(circle.max.y),
    );
    let radius_x = circle.width() / 2.0;
    let radius_y = circle.height() / 2.0;
    let dx = (start.x - center.x) / radius_x;
    let dy = (start.y - center.y) / radius_y;
    let distance = dx.hypot(dy);
    if distance <= 1.0 || !distance.is_finite() {
        return None;
    }
    let ux = dx / distance;
    let uy = dy / distance;
    let along = 1.0 / distance;
    let across = (1.0 - along * along).sqrt();
    let tangent = |sign: f64| {
        Point::new(
            center.x + radius_x * (ux * along - sign * uy * across),
            center.y + radius_y * (uy * along + sign * ux * across),
        )
    };
    Some([start, tangent(1.0), tangent(-1.0)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Affine, SceneObject,
        scene::{Rgba, SceneObjectPayload, StepObject},
    };

    #[test]
    fn untouched_steps_stay_circular_and_inside_tips_do_not_make_degenerate_pointers() {
        let bounds = Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap();
        for start in [
            None,
            Some(Point::new(10.0, 10.0)),
            Some(Point::new(20.0, 10.0)),
        ] {
            let geometry = StepGeometry::new(bounds, start);
            assert!(geometry.pointer.is_none());
            assert!(geometry.contains(Point::new(10.0, 10.0)));
            assert!(!geometry.contains(Point::new(0.0, 0.0)));
            assert!(!geometry.contains(Point::new(30.0, 10.0)));
        }
    }

    #[test]
    fn pointer_joins_the_circle_tangentially_in_every_direction() {
        let bounds = Rect::from_xywh(10.0, 20.0, 20.0, 40.0).unwrap();
        let center = Point::<Local>::new(20.0, 40.0);
        for (dx, dy) in [
            (4.0, 0.0),
            (4.0, 4.0),
            (0.0, 4.0),
            (-4.0, 4.0),
            (-4.0, 0.0),
            (-4.0, -4.0),
            (0.0, -4.0),
            (4.0, -4.0),
        ] {
            let tip = Point::new(center.x + 10.0 * dx, center.y + 20.0 * dy);
            let geometry = StepGeometry::new(bounds, Some(tip));
            let [start, a, b] = geometry.pointer.unwrap();
            assert_eq!(start, tip);
            assert!(geometry.contains(Point::new(
                center.x.midpoint(tip.x),
                center.y.midpoint(tip.y)
            )));
            for tangent in [a, b] {
                let tx = (tangent.x - center.x) / 10.0;
                let ty = (tangent.y - center.y) / 20.0;
                assert!((tx * tx + ty * ty - 1.0).abs() < 1e-10);
                assert!((tx * (dx - tx) + ty * (dy - ty)).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn steps_require_the_profile_and_round_trip_optional_pointer_tips() {
        let mut value = serde_json::json!({
            "label": 7, "fill_color": Rgba::RED, "text_color": Rgba::WHITE,
        });
        assert!(serde_json::from_value::<StepObject>(value.clone()).is_err());
        value["profile"] = serde_json::json!(0);
        let mut step: StepObject = serde_json::from_value(value).unwrap();
        assert!(step.start.is_none());
        assert!(serde_json::to_value(&step).unwrap().get("start").is_none());
        step.start = Some(Point::new(-50.0, 90.0));
        let restored: StepObject =
            serde_json::from_str(&serde_json::to_string(&step).unwrap()).unwrap();
        assert_eq!(restored, step);
        step.start = Some(Point::new(f64::NAN, 0.0));
        assert!(
            SceneObject::new(
                Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap(),
                SceneObjectPayload::Step(step),
            )
            .is_err()
        );
    }
}
