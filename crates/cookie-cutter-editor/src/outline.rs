//! Shared region and selection outlines for the editor and settings previews.
use egui::Color32;

pub fn outline_color(color: &cookie_cutter_core::config::HexColor) -> Color32 {
    let hex = color.0.strip_prefix('#').unwrap_or("");
    let byte = |index| {
        hex.get(index..index + 2)
            .and_then(|v| u8::from_str_radix(v, 16).ok())
            .unwrap_or(255)
    };
    Color32::from_rgba_unmultiplied(
        byte(0),
        byte(2),
        byte(4),
        if hex.len() == 8 { byte(6) } else { 255 },
    )
}

pub fn selection_outline(
    painter: &egui::Painter,
    mut points: Vec<egui::Pos2>,
    colors: &[cookie_cutter_core::config::HexColor],
    speed: f64,
    time: f32,
) {
    if points.is_empty()
        || colors.is_empty()
        || !egui::Rect::from_points(&points).intersects(painter.clip_rect())
    {
        return;
    }
    points.push(points[0]);
    if colors.len() == 1 {
        painter.add(egui::Shape::line(points, (1., outline_color(&colors[0]))));
        return;
    }
    // Walk the perimeter once, carrying color and phase around every corner.
    // Work is proportional to the visible path, not palette length times path.
    let phase = (-f64::from(time) * speed).rem_euclid(colors.len() as f64 * 4.);
    let mut index = (phase / 4.) as usize;
    let mut remaining = 4. - (phase % 4.) as f32;
    let mut run = vec![points[0]];
    // Advance phase along off-monitor edges too, but only queue paths that
    // can reach this canvas. Submit the dashes under one paint-list lock.
    let visible = painter.clip_rect().expand(2.);
    let palette: Vec<_> = colors.iter().map(outline_color).collect();
    let mut paths = Vec::new();
    for edge in points.windows(2) {
        let mut from = edge[0];
        let to = edge[1];
        let mut length = from.distance(to);
        while length > 0. {
            let distance = remaining.min(length);
            let next = from + (to - from) * (distance / length);
            run.push(next);
            remaining -= distance;
            length -= distance;
            from = next;
            if remaining <= 0. {
                if visible.intersects(egui::Rect::from_points(&run)) {
                    paths.push(egui::Shape::line(
                        std::mem::take(&mut run),
                        (1., palette[index]),
                    ));
                }
                run.clear();
                run.push(next);
                index = (index + 1) % colors.len();
                remaining = 4.;
            }
        }
    }
    if run.len() > 1 {
        paths.push(egui::Shape::line(run, (1., palette[index])));
    }
    painter.extend(paths);
    if speed > 0. {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(40));
    }
}
