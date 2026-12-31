//! Preview at one source pixel per framebuffer pixel. Exports and
//! resampled documents keep the original, linearly sampled textures.
use super::*;

/// A straight rectangle repeats the same rows and columns between its
/// corners. Preserve Cairo's exact edge pixels, even for partially clipped
/// rectangles, and stretch just one interior texel on each axis.
fn rectangle(
    bytes: &[u8],
    stride: usize,
    [width, height]: [u32; 2],
    border: usize,
) -> Option<(egui::ColorImage, egui::Mesh)> {
    let (w, h) = (width as usize, height as usize);
    if w <= 2 * border || h <= 2 * border || border > 128 {
        return None;
    }
    let side = 2 * border + 1;
    let index = |i: usize, len: usize| if i <= border { i } else { len - side + i };
    let mut pixels = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let offset = index(y, h) * stride + index(x, w) * 4;
            pixels.push(cairo_color(&bytes[offset..offset + 4]));
        }
    }
    let mut mesh = egui::Mesh::default();
    let axis = |len: usize| [0, border, len - border, len];
    let tex = axis(side);
    let uv = |i: usize| tex[i] as f32 / side as f32;
    let pos = |x: usize, y: usize| Pos2::new(axis(w)[x] as f32, axis(h)[y] as f32);
    for y in 0..3 {
        for x in 0..3 {
            if (tex[y]..tex[y + 1]).all(|row| {
                pixels[row * side + tex[x]..row * side + tex[x + 1]]
                    .iter()
                    .all(|p| *p == Color32::TRANSPARENT)
            }) {
                continue;
            }
            mesh.add_rect_with_uv(
                egui::Rect::from_min_max(pos(x, y), pos(x + 1, y + 1)),
                egui::Rect::from_min_max(Pos2::new(uv(x), uv(y)), Pos2::new(uv(x + 1), uv(y + 1))),
                Color32::WHITE,
            );
        }
    }
    Some((egui::ColorImage::new([side, side], pixels), mesh))
}

/// Bound the occupied columns of each horizontal band by intersecting the
/// actual shaft and head polygon edges with that band. Pad for Cairo AA.
fn arrow_columns(
    polygons: &[Vec<Point<GlobalLogical>>],
    bounds: Rect<GlobalLogical>,
    y: usize,
    rows: usize,
) -> std::ops::Range<usize> {
    let top = bounds.min.y + y as f64 - 2.;
    let bottom = top + rows as f64 + 4.;
    let mut left = f64::INFINITY;
    let mut right = f64::NEG_INFINITY;
    for points in polygons {
        for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
            let (a, b) = if a.y <= b.y { (a, b) } else { (b, a) };
            if b.y < top || a.y > bottom {
                continue;
            }
            let x = |y: f64| a.x + (b.x - a.x) * ((y - a.y) / (b.y - a.y));
            let start = if a.y < top { x(top) } else { a.x };
            let end = if b.y > bottom { x(bottom) } else { b.x };
            left = left.min(start).min(end);
            right = right.max(start).max(end);
        }
    }
    (left - bounds.min.x - 2.).floor() as usize..(right - bounds.min.x + 2.).ceil() as usize
}

pub(super) fn pack_shape(
    object: &SceneObject,
    bounds: Rect<GlobalLogical>,
    unmasked: bool,
    bytes: &[u8],
    stride: usize,
    size: [u32; 2],
) -> Option<(egui::ColorImage, egui::Mesh)> {
    match &object.payload {
        SceneObjectPayload::Rectangle(style)
            if unmasked
                && style.shape == cookie_cutter_core::config::ShapeKind::Rectangle
                && object.transform.xx == 1.
                && object.transform.yy == 1.
                && object.transform.xy == 0.
                && object.transform.yx == 0. =>
        {
            let border = (2. * style.stroke_width + style.corner_radius).ceil() as usize + 3;
            rectangle(bytes, stride, size, border).or_else(|| pack(bytes, stride, size))
        }
        SceneObjectPayload::Arrow(arrow) => {
            let polygons = cookie_cutter_core::shapes::arrow_polygons(object, arrow);
            blocks::<16>(bytes, stride, size, |y, rows| {
                arrow_columns(&polygons, bounds, y, rows)
            })
        }
        SceneObjectPayload::Rectangle(_) | SceneObjectPayload::Ellipse(_) => {
            blocks::<16>(bytes, stride, size, |_, _| 0..size[0] as usize)
        }
        _ => pack(bytes, stride, size),
    }
}

/// Fit only occupied blocks into a nearest-sampled texture. Cairo still
/// draws one continuous path, including joins, soft edges and eraser masks.
pub(super) fn pack(
    bytes: &[u8],
    stride: usize,
    [width, height]: [u32; 2],
) -> Option<(egui::ColorImage, egui::Mesh)> {
    blocks::<64>(bytes, stride, [width, height], |_, _| 0..width as usize)
}

fn blocks<const SIDE: usize>(
    bytes: &[u8],
    stride: usize,
    [width, height]: [u32; 2],
    columns: impl Fn(usize, usize) -> std::ops::Range<usize>,
) -> Option<(egui::ColorImage, egui::Mesh)> {
    const EMPTY: [u8; 64 * 4] = [0; 64 * 4];
    let (w, h) = (width as usize, height as usize);
    if w * h < 256 * 256 {
        return None;
    }
    let mut blocks = Vec::new();
    for y in (0..h).step_by(SIDE) {
        let rows = (h - y).min(SIDE);
        let range = columns(y, rows);
        for x in (range.start / SIDE * SIDE..range.end.min(w)).step_by(SIDE) {
            let cols = (w - x).min(SIDE);
            if (y..y + rows).any(|row| {
                let start = row * stride + x * 4;
                bytes[start..start + cols * 4] != EMPTY[..cols * 4]
            }) {
                blocks.push((x, y, cols, rows));
                if blocks.len() > 1024 || blocks.len() * SIDE * SIDE > w * h / 2 {
                    return None;
                }
            }
        }
    }
    if blocks.is_empty() {
        return None;
    }
    let columns = blocks.len().isqrt();
    let size = [columns * SIDE, blocks.len().div_ceil(columns) * SIDE];
    let mut image = egui::ColorImage::filled(size, Color32::TRANSPARENT);
    let mut mesh = egui::Mesh::default();
    for (i, (x, y, cols, rows)) in blocks.into_iter().enumerate() {
        let (u, v) = (i % columns * SIDE, i / columns * SIDE);
        for row in 0..rows {
            let start = (y + row) * stride + x * 4;
            let dst = (v + row) * size[0] + u;
            for (color, pixel) in image.pixels[dst..dst + cols]
                .iter_mut()
                .zip(bytes[start..start + cols * 4].chunks_exact(4))
            {
                *color = cairo_color(pixel);
            }
        }
        let uv =
            |x: usize, y: usize| Pos2::new(x as f32 / size[0] as f32, y as f32 / size[1] as f32);
        mesh.add_rect_with_uv(
            egui::Rect::from_min_size(
                Pos2::new(x as f32, y as f32),
                egui::vec2(cols as f32, rows as f32),
            ),
            egui::Rect::from_min_max(uv(u, v), uv(u + cols, v + rows)),
            Color32::WHITE,
        );
    }
    Some((image, mesh))
}

/// Filters sample in document coordinates. Align their backing texture to
/// larger blocks so most gestures only change the visible scissor.
pub(super) fn backing(
    bounds: Rect<GlobalLogical>,
    document: Rect<GlobalLogical>,
    budget: &cookie_cutter_core::ImageMemoryBudget,
) -> Rect<GlobalLogical> {
    let lo = |x: f64| (x / 256.).floor() * 256.;
    let hi = |x: f64| (x / 256.).ceil() * 256.;
    let expanded = Rect {
        min: Point::new(
            lo(bounds.min.x).max(document.min.x),
            lo(bounds.min.y).max(document.min.y),
        ),
        max: Point::new(
            hi(bounds.max.x).min(document.max.x),
            hi(bounds.max.y).min(document.max.y),
        ),
    };
    let area = expanded.width() * expanded.height();
    // Bound prefetch and leave room for retained pixels and both blur halos.
    if area <= bounds.width() * bounds.height() * 2.
        && area <= 8_388_608.
        && (expanded.width() + 192.) * (expanded.height() + 192.) * 32. <= budget.available() as f64
    {
        expanded
    } else {
        bounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_edges_and_intersections_reproduce_every_cairo_pixel() {
        let (w, h) = (527, 349);
        let mut data = vec![0u8; w * h * 4];
        for (x, y) in [(0, 0), (63, 64), (64, 64), (129, 230), (526, 348)] {
            let i = (y * w + x) * 4;
            data[i..i + 4].copy_from_slice(&0x7f312305_u32.to_ne_bytes());
        }
        let (atlas, mesh) = pack(&data, w * 4, [w as u32, h as u32]).unwrap();
        let mut actual = vec![Color32::TRANSPARENT; w * h];
        for quad in mesh.vertices.chunks_exact(4) {
            let u = (quad[0].uv.x * atlas.size[0] as f32).round() as usize;
            let v = (quad[0].uv.y * atlas.size[1] as f32).round() as usize;
            for y in quad[0].pos.y as usize..quad[3].pos.y as usize {
                for x in quad[0].pos.x as usize..quad[3].pos.x as usize {
                    actual[y * w + x] = atlas[(
                        u + x - quad[0].pos.x as usize,
                        v + y - quad[0].pos.y as usize,
                    )];
                }
            }
        }
        assert_eq!(
            actual,
            surface_image(&data, w * 4, [w as u32, h as u32]).pixels
        );
        data.fill(255);
        assert!(pack(&data, w * 4, [w as u32, h as u32]).is_none());
    }
}
