//! Shared selection chrome geometry for interaction and presentation.

use crate::{
    GlobalLogical, Point, Rect, SceneObject,
    scene::{ArrowObject, SceneObjectPayload},
};

/// Axis-aligned bounds of the visible selection outline.
pub fn object_selection_bounds(object: &SceneObject) -> Option<Rect<GlobalLogical>> {
    if matches!(object.payload, SceneObjectPayload::Step(_)) {
        return Some(object.global_bounds());
    }
    let corners = object_selection_outline_points(object);
    let min_x = corners.iter().map(|point| point.x).reduce(f64::min)?;
    let min_y = corners.iter().map(|point| point.y).reduce(f64::min)?;
    let max_x = corners.iter().map(|point| point.x).reduce(f64::max)?;
    let max_y = corners.iter().map(|point| point.y).reduce(f64::max)?;
    Rect::from_min_max(Point::new(min_x, min_y), Point::new(max_x, max_y)).ok()
}

/// Selection corners, following a single object's retained transform.
pub fn object_selection_outline_points(object: &SceneObject) -> [Point<GlobalLogical>; 4] {
    if let SceneObjectPayload::Arrow(arrow) = &object.payload {
        let bounds = arrow_render_bounds(object, arrow);
        return [
            bounds.min,
            Point::new(bounds.max.x, bounds.min.y),
            bounds.max,
            Point::new(bounds.min.x, bounds.max.y),
        ];
    }
    let bounds = object.local_bounds;
    [
        Point::new(bounds.min.x, bounds.min.y),
        Point::new(bounds.max.x, bounds.min.y),
        Point::new(bounds.max.x, bounds.max.y),
        Point::new(bounds.min.x, bounds.max.y),
    ]
    .map(|point| object.transform.transform_point(point))
}

/// Bounds of the rendered arrow shaft and heads.
pub fn arrow_render_bounds(object: &SceneObject, arrow: &ArrowObject) -> Rect<GlobalLogical> {
    let mut points: Vec<_> = crate::shapes::arrow_polygons(object, arrow)
        .into_iter()
        .flatten()
        .collect();
    points.push(object.transform.transform_point(arrow.start));
    points.push(object.transform.transform_point(arrow.end));
    let half_stroke = 1.;
    let min_x = points
        .iter()
        .map(|point| point.x)
        .fold(f64::INFINITY, f64::min)
        - half_stroke;
    let min_y = points
        .iter()
        .map(|point| point.y)
        .fold(f64::INFINITY, f64::min)
        - half_stroke;
    let max_x = points
        .iter()
        .map(|point| point.x)
        .fold(f64::NEG_INFINITY, f64::max)
        + half_stroke;
    let max_y = points
        .iter()
        .map(|point| point.y)
        .fold(f64::NEG_INFINITY, f64::max)
        + half_stroke;
    Rect {
        min: Point::new(min_x, min_y),
        max: Point::new(max_x, max_y),
    }
}
