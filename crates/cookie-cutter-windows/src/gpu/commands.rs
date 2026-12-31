//! Pack only the objects and stroke segments that can affect this dispatch.
//! All coordinates are relative to the capture origin (which may be negative).
use cookie_cutter_core::{
    GlobalLogical, Local, Point, Rect, SceneObject,
    config::ShapeKind,
    scene::{Rgba, SceneObjectPayload as Payload, StrokeSample},
    shapes,
};
use cookie_cutter_render::preview::{PixelBounds, Preview};

// Three header vectors, followed by variable length records. See preview.wgsl.
// Bound both parameter storage and the work any one pixel can trigger.
pub(super) const CAPACITY: usize = 4096;
const RECT: f32 = 1.;
const ELLIPSE: f32 = 2.;
const STROKE: f32 = 3.;
const ERASE: f32 = 4.;
const POLYGON: f32 = 5.;
const ARROW: f32 = 6.;

type Word = [f32; 4];

pub(super) struct Commands {
    pub(super) data: Vec<Word>,
    pub(super) radius: u32,
    origin: Point<GlobalLogical>,
}

impl Commands {
    pub(super) fn empty(origin: Point<GlobalLogical>, area: PixelBounds) -> Self {
        Self {
            data: vec![
                [
                    area.min_x as f32,
                    area.min_y as f32,
                    area.width() as f32,
                    area.height() as f32,
                ],
                [3., 0., 0., 0.],
                [0.; 4],
            ],
            radius: 0,
            origin,
        }
    }

    // Return None for text, overlapping filters, privacy tools, or a scene
    // too large for one dispatch. Those patches use the exact CPU rasterizer.
    pub(super) fn for_patch(
        origin: Point<GlobalLogical>,
        preview: &Preview,
        objects: &[SceneObject],
        area: PixelBounds,
    ) -> Option<Self> {
        let mut commands = Self::empty(origin, area);
        for object in objects {
            if preview
                .bounds(object)
                .and_then(|b| b.intersection(area))
                .is_none()
            {
                continue;
            }
            let t = object.transform;
            if let Payload::Blur { radius } = object.payload {
                if commands.radius != 0
                    || radius > 64.
                    || t.xy != 0.
                    || t.yx != 0.
                    || t.xx <= 0.
                    || t.yy <= 0.
                    || objects.iter().any(|o| {
                        o.visible
                            && matches!(
                                o.payload,
                                Payload::StrongBlur { .. } | Payload::StrongPixelate { .. }
                            )
                    })
                {
                    return None;
                }
                commands.radius = radius.ceil().max(1.) as u32;
                commands.data[1][1] = commands.radius as f32;
                let b = object.global_bounds();
                commands.data[2] = commands.line(b.min, b.max);
                continue;
            }
            let start = commands.data.len();
            let inverse = t.inverse().ok()?;
            let offset = inverse.transform_point(origin);
            let b = object.local_bounds;
            // Metadata, two inverse rows with forward axis lengths, local
            // rectangle, foreground and secondary color.
            commands.data.extend([
                [0.; 4],
                [
                    inverse.xx as f32,
                    inverse.xy as f32,
                    offset.x as f32,
                    t.xx.hypot(t.yx) as f32,
                ],
                [
                    inverse.yx as f32,
                    inverse.yy as f32,
                    offset.y as f32,
                    t.xy.hypot(t.yy) as f32,
                ],
                [
                    b.min.x as f32,
                    b.min.y as f32,
                    b.max.x as f32,
                    b.max.y as f32,
                ],
                [0.; 4],
                [0.; 4],
            ]);
            let meta = match &object.payload {
                Payload::Rectangle(s) | Payload::Ellipse(s) => {
                    let kind = if matches!(object.payload, Payload::Ellipse(_)) {
                        ELLIPSE
                    } else if s.shape == ShapeKind::Rectangle {
                        RECT
                    } else {
                        let points = shapes::outline(s.shape, s.sides, b);
                        for (a, b) in edges(&points) {
                            commands
                                .data
                                .push(commands.line(t.transform_point(a), t.transform_point(b)));
                        }
                        POLYGON
                    };
                    commands.data[start + 4] = color(s.stroke_color);
                    commands.data[start + 5] = color(s.fill_color);
                    [kind, 0., s.stroke_width as f32, s.corner_radius as f32]
                }
                Payload::Arrow(a) => {
                    commands.data[start + 4] = color(a.stroke_color);
                    commands.data[start + 5] = color(a.end_color.unwrap_or(a.stroke_color));
                    commands
                        .data
                        .push(commands.line(t.transform_point(a.start), t.transform_point(a.end)));
                    for polygon in shapes::arrow_polygons(object, a) {
                        commands.data.push([polygon.len() as f32, 0., 0., 0.]);
                        for (a, b) in edges(&polygon) {
                            commands.data.push(commands.line(a, b));
                        }
                    }
                    [ARROW, 0., 0., 0.]
                }
                Payload::Pencil(_) | Payload::Brush(_) | Payload::Eraser { .. } => {
                    let (kind, samples, width, hardness, ink) = match &object.payload {
                        Payload::Pencil(p) => (STROKE, &p.samples, p.width, 1., color(p.color)),
                        Payload::Brush(b) => {
                            (STROKE, &b.samples, b.size, b.hardness, color(b.color))
                        }
                        Payload::Eraser {
                            samples,
                            width,
                            hardness,
                        } => (ERASE, samples, *width, *hardness, [0.; 4]),
                        _ => unreachable!(),
                    };
                    commands.data[start + 4] = ink;
                    let global = Rect::from_xywh(
                        origin.x + f64::from(area.min_x),
                        origin.y + f64::from(area.min_y),
                        f64::from(area.width()),
                        f64::from(area.height()),
                    )
                    .ok()?;
                    let local = inverse.transform_rect_bounds(global);
                    if !commands.segments(samples, width * 0.5, local)? {
                        commands.data.truncate(start);
                        continue;
                    }
                    [kind, 0., (width * 0.5) as f32, hardness as f32]
                }
                _ => return None,
            };
            if commands.data.len() > CAPACITY {
                return None;
            }
            commands.data[start] = meta;
            commands.data[start][1] = commands.data.len() as f32;
        }
        commands.data[1][0] = commands.data.len() as f32;
        // Append the symmetric half-kernel after the annotation records.
        // The radius cap keeps weighted RGBA sums inside u32.
        if commands.radius != 0 {
            let taps = cookie_cutter_render::BlurKernel::new(commands.radius)
                .ok()?
                .weights();
            commands.data[1][2] = taps.iter().sum::<u64>() as f32;
            for chunk in taps[commands.radius as usize..].chunks(4) {
                commands.data.push(std::array::from_fn(|i| {
                    chunk.get(i).copied().unwrap_or(0) as f32
                }));
            }
            if commands.data.len() > CAPACITY {
                return None;
            }
        }
        if commands.data.iter().flatten().any(|v| !v.is_finite()) {
            return None;
        }
        Some(commands)
    }

    fn line(&self, a: Point<GlobalLogical>, b: Point<GlobalLogical>) -> Word {
        [
            (a.x - self.origin.x) as f32,
            (a.y - self.origin.y) as f32,
            (b.x - self.origin.x) as f32,
            (b.y - self.origin.y) as f32,
        ]
    }

    fn segments(
        &mut self,
        samples: &[StrokeSample],
        radius: f64,
        area: Rect<Local>,
    ) -> Option<bool> {
        let start = self.data.len();
        let sample = |s: &StrokeSample| {
            [
                s.position.x as f32,
                s.position.y as f32,
                s.pressure,
                s.opacity,
            ]
        };
        if let [one] = samples {
            self.data.extend([sample(one); 2]);
        }
        for pair in samples.windows(2) {
            let (a, b) = (pair[0].position, pair[1].position);
            if a.x.max(b.x) + radius < area.min.x
                || a.x.min(b.x) - radius > area.max.x
                || a.y.max(b.y) + radius < area.min.y
                || a.y.min(b.y) - radius > area.max.y
            {
                continue;
            }
            if self.data.len() + 2 > CAPACITY {
                return None;
            }
            self.data.extend([sample(&pair[0]), sample(&pair[1])]);
        }
        Some(self.data.len() != start)
    }
}

fn edges<T: Copy>(points: &[T]) -> impl Iterator<Item = (T, T)> + '_ {
    points
        .iter()
        .copied()
        .zip(points.iter().copied().cycle().skip(1))
}

fn color(c: Rgba) -> Word {
    [c.red, c.green, c.blue, c.alpha]
}
