//! Reuse only when the existing Cairo raster would receive identical inputs.
use super::*;

pub(super) fn translated_pixels(
    previous: &SceneObject,
    current: &SceneObject,
    from: Rect<GlobalLogical>,
    to: Rect<GlobalLogical>,
    scale: f64,
) -> bool {
    if previous.payload != current.payload
        || previous.local_bounds != current.local_bounds
        || previous.transform.xx != current.transform.xx
        || previous.transform.xy != current.transform.xy
        || previous.transform.yx != current.transform.yx
        || previous.transform.yy != current.transform.yy
        || from.width() != to.width()
        || from.height() != to.height()
    {
        return false;
    }
    for (old, new) in [
        (previous.transform.tx, current.transform.tx),
        (previous.transform.ty, current.transform.ty),
    ] {
        let delta = new * scale - old * scale;
        if !delta.is_finite() || delta.fract() != 0. {
            return false;
        }
    }
    match &current.payload {
        SceneObjectPayload::Rectangle(_) | SceneObjectPayload::Ellipse(_) => {
            // These paths use cairo_matrix directly. Equal offsets, dimensions,
            // payload and linear transform preserve every antialiasing input.
            previous.transform.tx - from.min.x == current.transform.tx - to.min.x
                && previous.transform.ty - from.min.y == current.transform.ty - to.min.y
        }
        SceneObjectPayload::Text(_) => {
            let old = previous.global_bounds();
            let new = current.global_bounds();
            // Pango receives these extents and relative drawing origin. Require
            // exact equality rather than rounding a nearly aligned movement.
            old.width() == new.width()
                && old.height() == new.height()
                && old.min.x - from.min.x == new.min.x - to.min.x
                && old.min.y - from.min.y == new.min.y - to.min.y
        }
        _ => false,
    }
}
