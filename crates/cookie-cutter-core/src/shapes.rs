//! Shared outlines for shape rendering and hit testing.
use crate::{
    GlobalLogical, Local, Point, Rect, SceneObject,
    config::{ArrowHead, ShapeKind},
    scene::ArrowObject,
};

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "side counts are clamped to 3 through 32 before conversion"
)]
pub fn outline(kind: ShapeKind, sides: f64, bounds: Rect<Local>) -> Vec<Point<Local>> {
    let count = match kind {
        ShapeKind::Triangle => 3,
        ShapeKind::Diamond => 4,
        ShapeKind::Hexagon => 6,
        _ => sides.round().clamp(3., 32.) as u32,
    };
    let normalized: Vec<(f64, f64)> = match kind {
        ShapeKind::Rectangle => vec![(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)],
        ShapeKind::Heart => (0..96)
            .map(|i| {
                let t = f64::from(i) * std::f64::consts::TAU / 96.;
                (
                    t.sin().powi(3),
                    -(13. * t.cos() - 5. * (2. * t).cos() - 2. * (3. * t).cos() - (4. * t).cos())
                        / 17.,
                )
            })
            .collect(),
        _ => (0..if kind == ShapeKind::Star {
            count * 2
        } else {
            count
        })
            .map(|i| {
                let n = if kind == ShapeKind::Star {
                    count * 2
                } else {
                    count
                };
                let t = f64::from(i) * std::f64::consts::TAU / f64::from(n)
                    - std::f64::consts::FRAC_PI_2;
                let r = if kind == ShapeKind::Star && i % 2 == 1 {
                    0.45
                } else {
                    1.
                };
                (t.cos() * r, t.sin() * r)
            })
            .collect(),
    };
    normalized
        .into_iter()
        .map(|(x, y)| {
            Point::new(
                bounds.min.x + (x + 1.) * bounds.width() / 2.,
                bounds.min.y + (y + 1.) * bounds.height() / 2.,
            )
        })
        .collect()
}

pub fn contains<S: crate::geometry::CoordinateSpace>(points: &[Point<S>], point: Point<S>) -> bool {
    let mut inside = false;
    for (a, b) in points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .take(points.len())
    {
        if (a.y > point.y) != (b.y > point.y)
            && point.x < (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x
        {
            inside = !inside;
        }
    }
    inside
}

/// Filled polygons for a tapered shaft and independently chosen endpoint heads.
pub fn arrow_polygons(object: &SceneObject, arrow: &ArrowObject) -> Vec<Vec<Point<GlobalLogical>>> {
    let start = object.transform.transform_point(arrow.start);
    let end = object.transform.transform_point(arrow.end);
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length = dx.hypot(dy);
    if length <= f64::EPSILON {
        return vec![];
    }
    let unit = (dx / length, dy / length);
    let normal = (-unit.1, unit.0);
    let width0 = arrow.stroke_width;
    let width1 = arrow.end_stroke_width;

    let end_head = arrow.end_head;
    let maximum_head = length
        * if arrow.start_head != ArrowHead::None && end_head != ArrowHead::None {
            0.4
        } else {
            0.8
        };
    let start_size = arrow.head_size.min(maximum_head);
    let end_size = arrow
        .end_head_size
        .unwrap_or(arrow.head_size)
        .min(maximum_head);
    // Join the shaft at the head outline, keeping a thick shaft from sticking
    // through the narrowing tip. Each head owns its complete tip geometry.
    let join = |head, width: f64, head_size: f64| {
        let half = width / 2.;
        match head {
            ArrowHead::None => (0., half),
            ArrowHead::Filled => (head_size, half.min(head_size * 0.55)),
            ArrowHead::Diamond => {
                let half = half.min(head_size / 2.);
                (head_size - half, half)
            }
            ArrowHead::Circle => {
                let radius = head_size / 2.;
                let half = half.min(radius);
                (
                    radius + (radius * radius - half * half).max(0.).sqrt(),
                    half,
                )
            }
            ArrowHead::Bar => (width.max(1.).min(head_size), half.min(head_size * 0.55)),
            ArrowHead::Open => {
                let half = half.min(head_size * 0.55);
                (half / 0.55, half)
            }
        }
    };
    let (shaft_start, half0) = join(arrow.start_head, width0, start_size);
    let (end_inset, half1) = join(end_head, width1, end_size);
    let shaft_end = length - end_inset;
    let point_at = |x: f64, y: f64| {
        Point::new(
            start.x + unit.0 * x + normal.0 * y,
            start.y + unit.1 * x + normal.1 * y,
        )
    };
    let mut polygons = vec![vec![
        point_at(shaft_start, -half0),
        point_at(shaft_end, -half1),
        point_at(shaft_end, half1),
        point_at(shaft_start, half0),
    ]];
    for (at, dir, head, width, head_size) in [
        (0., 1., arrow.start_head, width0, start_size),
        (length, -1., end_head, width1, end_size),
    ] {
        let head_point = |x: f64, y: f64| point_at(at + dir * x, y);
        match head {
            ArrowHead::None => {
                // The outward semicircle rounds the bare endpoint without
                // widening the tapered shaft or overlapping the opposite head.
                let radius = width / 2.;
                if radius > 0. {
                    polygons.push(
                        (0..=32)
                            .map(|i| {
                                let angle = f64::from(i) * std::f64::consts::PI / 32.;
                                head_point(-radius * angle.sin(), radius * angle.cos())
                            })
                            .collect(),
                    );
                }
            }
            ArrowHead::Filled => polygons.push(vec![
                head_point(0., 0.),
                head_point(head_size, head_size * 0.55),
                head_point(head_size, -head_size * 0.55),
            ]),
            ArrowHead::Diamond => polygons.push(vec![
                head_point(0., 0.),
                head_point(head_size * 0.5, head_size * 0.5),
                head_point(head_size, 0.),
                head_point(head_size * 0.5, -head_size * 0.5),
            ]),
            ArrowHead::Circle => polygons.push(
                (0..32)
                    .map(|i| {
                        let angle = f64::from(i) * std::f64::consts::TAU / 32.;
                        head_point(
                            head_size / 2. + angle.cos() * head_size / 2.,
                            angle.sin() * head_size / 2.,
                        )
                    })
                    .collect(),
            ),
            ArrowHead::Bar => polygons.push(vec![
                head_point(0., -head_size * 0.55),
                head_point(width.max(1.).min(head_size), -head_size * 0.55),
                head_point(width.max(1.).min(head_size), head_size * 0.55),
                head_point(0., head_size * 0.55),
            ]),
            ArrowHead::Open => {
                // A single V with an exact tip. Offset the inner legs by the
                // requested perpendicular stroke thickness, capped for tiny heads.
                let spread = head_size * 0.55;
                let thickness = (width.max(1.) * 1.3025_f64.sqrt()).min(spread);
                polygons.push(vec![
                    head_point(0., 0.),
                    head_point(head_size, spread),
                    head_point(head_size, spread - thickness),
                    head_point(thickness / 0.55, 0.),
                    head_point(head_size, -spread + thickness),
                    head_point(head_size, -spread),
                ]);
            }
        }
    }
    for polygon in &mut polygons {
        let area: f64 = polygon
            .iter()
            .zip(polygon.iter().cycle().skip(1))
            .take(polygon.len())
            .map(|(shaft_start, shaft_end)| {
                shaft_start.x * shaft_end.y - shaft_end.x * shaft_start.y
            })
            .sum();
        if area < 0. {
            polygon.reverse();
        }
    }
    polygons
}

/// Endpoint colors, interpolated as straight RGBA (matching Cairo gradients) along the arrow axis.
#[allow(
    clippy::cast_possible_truncation,
    reason = "interpolation is clamped to a unit fraction"
)]
pub fn arrow_color_at(
    object: &SceneObject,
    arrow: &ArrowObject,
    point: Point<GlobalLogical>,
) -> crate::scene::Rgba {
    let start = object.transform.transform_point(arrow.start);
    let end = object.transform.transform_point(arrow.end);
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0. {
        (((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared).clamp(0., 1.)
            as f32
    } else {
        0.
    };
    let a = arrow.stroke_color;
    let b = arrow.end_color.unwrap_or(a);
    let alpha = a.alpha * (1. - t) + b.alpha * t;
    let channel = |a_color: f32, b_color: f32| a_color * (1. - t) + b_color * t;
    crate::scene::Rgba {
        red: channel(a.red, b.red),
        green: channel(a.green, b.green),
        blue: channel(a.blue, b.blue),
        alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Affine,
        scene::{Rgba, SceneObjectPayload},
    };
    #[test]
    fn bounded_shape_outlines_include_concave_stars_and_hearts() {
        let bounds = Rect::from_xywh(0., 0., 100., 100.).unwrap();
        for kind in ShapeKind::ALL {
            let points = outline(kind, 7., bounds);
            assert!(points.len() >= 3 && points.len() <= 96);
            assert!(
                points
                    .iter()
                    .all(|p| p.x >= 0. && p.x <= 100. && p.y >= 0. && p.y <= 100.)
            );
            assert!(contains(&points, Point::new(50., 50.)), "{kind:?}");
        }
        assert_eq!(outline(ShapeKind::Polygon, 7., bounds).len(), 7);
        assert_eq!(outline(ShapeKind::Star, 7., bounds).len(), 14);
        assert!(!contains(
            &outline(ShapeKind::Heart, 5., bounds),
            Point::new(50., 5.)
        ));
    }
    #[test]
    fn thick_shaft_meets_normal_heads_at_their_bases() {
        let arrow = ArrowObject {
            end_color: None,
            end_head_size: None,
            start: Point::new(0., 0.),
            end: Point::new(200., 0.),
            stroke_width: 40.,
            end_stroke_width: 60.,
            head_size: 30.,
            start_head: ArrowHead::Filled,
            end_head: ArrowHead::Filled,
            stroke_color: Rgba::RED,
        };
        let object = SceneObject::new(
            Affine::new(1., 0., 0., 1., 0., 0.),
            Rect::from_xywh(0., 0., 200., 1.).unwrap(),
            SceneObjectPayload::Arrow(arrow.clone()),
        )
        .unwrap();
        let polygons = arrow_polygons(&object, &arrow);
        assert!(
            polygons[0]
                .iter()
                .all(|p| p.x >= 30. && p.x <= 170. && p.y.abs() <= 16.5)
        );
        // These points are outside the triangle; the shaft must not protrude here.
        for point in [Point::new(22., 18.), Point::new(178., 18.)] {
            assert!(polygons.iter().all(|polygon| !contains(polygon, point)));
        }
    }

    #[test]
    fn bare_arrow_ends_have_round_caps_at_their_own_stroke_width() {
        let arrow = ArrowObject {
            start: Point::new(20., 50.),
            end: Point::new(120., 50.),
            stroke_width: 20.,
            end_stroke_width: 40.,
            start_head: ArrowHead::None,
            end_head: ArrowHead::None,
            stroke_color: Rgba::RED,
            end_color: None,
            head_size: 14.,
            end_head_size: None,
        };
        let object = SceneObject::new(
            Affine::new(1., 0., 0., 1., 0., 0.),
            Rect::from_xywh(0., 0., 160., 100.).unwrap(),
            SceneObjectPayload::Arrow(arrow.clone()),
        )
        .unwrap();
        let polygons = arrow_polygons(&object, &arrow);
        let painted = |x, y| polygons.iter().any(|p| contains(p, Point::new(x, y)));
        // Outward centers are covered, but square corners and points beyond
        // each endpoint's radius are not. The two ends have different widths.
        assert!(painted(11., 50.));
        assert!(painted(139., 50.));
        for (x, y) in [(9., 50.), (141., 50.), (11., 59.), (139., 69.)] {
            assert!(!painted(x, y), "unexpected cap coverage at {x},{y}");
        }
    }

    #[test]
    fn arrow_taper_and_both_head_ends_share_positive_winding() {
        let mut arrow = ArrowObject {
            end_color: None,
            end_head_size: None,
            start: Point::new(10., 50.),
            end: Point::new(110., 50.),
            stroke_width: 2.,
            end_stroke_width: 20.,
            head_size: 18.,
            start_head: ArrowHead::None,
            end_head: ArrowHead::None,
            stroke_color: Rgba::RED,
        };
        let object = SceneObject::new(
            Affine::new(1., 0., 0., 1., 0., 0.),
            Rect::from_xywh(0., 0., 120., 100.).unwrap(),
            SceneObjectPayload::Arrow(arrow.clone()),
        )
        .unwrap();
        let shaft = arrow_polygons(&object, &arrow);
        assert!(contains(&shaft[0], Point::new(100., 57.)));
        assert!(!contains(&shaft[0], Point::new(20., 57.)));
        for head in [
            ArrowHead::Filled,
            ArrowHead::Open,
            ArrowHead::Diamond,
            ArrowHead::Circle,
            ArrowHead::Bar,
        ] {
            arrow.start_head = head;
            arrow.end_head = head;
            let polygons = arrow_polygons(&object, &arrow);
            assert!(polygons.len() >= 3);
            for polygon in polygons {
                let area: f64 = polygon
                    .iter()
                    .zip(polygon.iter().cycle().skip(1))
                    .take(polygon.len())
                    .map(|(a, b)| a.x * b.y - b.x * a.y)
                    .sum();
                assert!(area > 0., "{head:?}");
            }
        }
    }
}
