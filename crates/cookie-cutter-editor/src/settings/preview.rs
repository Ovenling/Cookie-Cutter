//! Tool previews use the same native reference renderer as screenshot export.
use cookie_cutter_core::{
    Affine, ColorDescription, Config, EditorDocument, ExportPlanner, GlobalLogical, Local,
    OutputSnapshot, OutputTransform, Point, Rect,
    config::{HexColor, ShapeKind, StrokeCap},
    scene::*,
};
use cookie_cutter_render::{CapturedOutput, Image, ReferenceRenderer};
use toml::Value;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

const LOGICAL_SIZE: egui::Vec2 = egui::vec2(380., 340.);
const CACHED_PREVIEWS: usize = 8;

#[derive(Clone, PartialEq)]
struct PreviewKey {
    tool: String,
    profile: u8,
    raster_scale_120: u32,
    canvas_size: [u32; 2],
    inputs: Value,
}

struct RenderRequest {
    revision: u64,
    key: PreviewKey,
    cancel: Arc<AtomicBool>,
}

struct RenderResponse {
    revision: u64,
    image: Result<egui::ColorImage, String>,
}

#[derive(Default)]
struct Mailbox {
    pending: Option<RenderRequest>,
    closed: bool,
}

/// One worker and one replaceable request keep slider drags bounded. Superseded
/// reference renders cooperate with cancellation rather than queueing old frames.
struct PreviewWorker {
    mailbox: Arc<(Mutex<Mailbox>, Condvar)>,
    responses: Receiver<RenderResponse>,
    cancel: Option<Arc<AtomicBool>>,
}

impl PreviewWorker {
    fn new() -> Result<Self, String> {
        let mailbox = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let inbox = Arc::clone(&mailbox);
        let (sender, responses) = mpsc::channel();
        std::thread::Builder::new()
            .name("settings-preview".into())
            .spawn(move || {
                loop {
                    let request = {
                        let (lock, wake) = &*inbox;
                        let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
                        while state.pending.is_none() && !state.closed {
                            state = wake.wait(state).unwrap_or_else(|error| error.into_inner());
                        }
                        if state.closed {
                            return;
                        }
                        state.pending.take().unwrap()
                    };
                    let image = render_request(&request);
                    if !request.cancel.load(Ordering::Acquire)
                        && sender
                            .send(RenderResponse {
                                revision: request.revision,
                                image,
                            })
                            .is_err()
                    {
                        return;
                    }
                }
            })
            .map_err(|error| format!("Cannot start preview: {error}"))?;
        Ok(Self {
            mailbox,
            responses,
            cancel: None,
        })
    }

    fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn request(&mut self, revision: u64, key: PreviewKey) {
        self.cancel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(Arc::clone(&cancel));
        let (lock, wake) = &*self.mailbox;
        lock.lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending = Some(RenderRequest {
            revision,
            key,
            cancel,
        });
        wake.notify_one();
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        self.cancel();
        let (lock, wake) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        state.pending = None;
        wake.notify_one();
    }
}

fn render_request(request: &RenderRequest) -> Result<egui::ColorImage, String> {
    // Parse only the settings this example consumes. Invalid unrelated fields
    // belong to Apply validation and must not disable an otherwise valid preview.
    let config: Config = request
        .key
        .inputs
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.to_string())?;
    config.validate().map_err(|error| error.to_string())?;
    let image = render_cancellable(
        &config,
        &request.key.tool,
        request.key.profile,
        request.key.raster_scale_120,
        request.key.canvas_size,
        &request.cancel,
    )?;
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_rgba(),
    ))
}

fn preview_inputs(values: &Value, tool: &str, profile: u8) -> Value {
    let profile_name = profile.to_string();
    let source = if profile == 0 {
        values.get("tools")
    } else {
        values
            .get("profiles")
            .and_then(|profiles| profiles.get(&profile_name))
    };
    let section = match tool {
        "star" | "heart" | "polygon" | "triangle" | "diamond" | "hexagon" => "rectangle",
        _ => tool,
    };
    let mut tools = toml::map::Map::new();
    for dependency in [
        Some(section),
        match tool {
            "strong_blur" => Some("blur"),
            "strong_pixelate" => Some("pixelate"),
            _ => None,
        },
    ]
    .into_iter()
    .flatten()
    {
        if let Some(value) = source.and_then(|tools| tools.get(dependency)) {
            tools.insert(dependency.into(), value.clone());
        }
    }
    let mut inputs = toml::map::Map::new();
    if profile == 0 {
        inputs.insert("tools".into(), Value::Table(tools));
    } else {
        inputs.insert(
            "profiles".into(),
            Value::Table(toml::map::Map::from_iter([(
                profile_name,
                Value::Table(tools),
            )])),
        );
    }
    if tool == "step"
        && let Some(start) = values
            .get("editor")
            .and_then(|editor| editor.get("step_counter_start"))
    {
        inputs.insert(
            "editor".into(),
            Value::Table(toml::map::Map::from_iter([(
                "step_counter_start".into(),
                start.clone(),
            )])),
        );
    }
    Value::Table(inputs)
}

#[derive(Default)]
pub struct Preview {
    desktop: Option<egui::TextureHandle>,
    key: Option<PreviewKey>,
    revision: u64,
    worker: Option<PreviewWorker>,
    pending: bool,
    texture: Option<egui::TextureHandle>,
    cache: VecDeque<(PreviewKey, egui::TextureHandle)>,
    error: Option<String>,
}

impl Preview {
    fn receive(&mut self, context: &egui::Context) {
        let Some(worker) = &self.worker else {
            return;
        };
        loop {
            let response = match worker.responses.try_recv() {
                Ok(response) => response,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = false;
                    self.texture = None;
                    self.error = Some("Preview worker stopped.".into());
                    self.worker = None;
                    break;
                }
            };
            if response.revision != self.revision {
                continue;
            }
            self.pending = false;
            match response.image {
                Ok(image) => {
                    let texture = context.load_texture(
                        "settings-preview",
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.cache
                        .push_back((self.key.clone().unwrap(), texture.clone()));
                    while self.cache.len() > CACHED_PREVIEWS {
                        self.cache.pop_front();
                    }
                    self.texture = Some(texture);
                    self.error = None;
                }
                Err(error) => {
                    self.texture = None;
                    self.error = Some(error);
                }
            }
        }
    }

    fn request(&mut self, key: PreviewKey) {
        if self.key.as_ref() == Some(&key) {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        if let Some(worker) = &mut self.worker {
            worker.cancel();
        }
        if self.key.as_ref().is_some_and(|previous| {
            previous.tool != key.tool || previous.canvas_size != key.canvas_size
        }) {
            self.texture = None;
        }
        self.key = Some(key.clone());
        self.error = None;
        self.pending = false;
        if let Some(index) = self.cache.iter().position(|(cached, _)| *cached == key) {
            let cached = self.cache.remove(index).unwrap();
            self.texture = Some(cached.1.clone());
            self.cache.push_back(cached);
            return;
        }
        if self.worker.is_none() {
            match PreviewWorker::new() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.error = Some(error);
                    return;
                }
            }
        }
        self.worker.as_mut().unwrap().request(self.revision, key);
        self.pending = true;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, values: &Value, tool: &str, profile: u8) {
        if tool == "qr" {
            if self.key.take().is_some() {
                self.revision = self.revision.wrapping_add(1);
                if let Some(worker) = &mut self.worker {
                    worker.cancel();
                }
                self.pending = false;
                self.texture = None;
                self.error = None;
            }
            let frame = preview_frame(ui);
            paint_qr_example(ui, frame, values);
            crate::test_geometry::record(ui.ctx(), "Preview frame", frame);
            return;
        }
        self.receive(ui.ctx());
        let frame = preview_frame(ui);
        let area = frame.shrink(8.);
        let fitted = fitted_image_rect(area);
        let mut image_rect = fitted;
        if !image_rect.is_positive() {
            return;
        }
        let mut canvas_size = [380, 340];
        if matches!(tool, "highlight" | "blur_highlight") {
            // Extend the source, rather than stretching the clear rectangle or
            // leaving the letterbox outside the spotlight effect. Quantized
            // margins keep resize drags from invalidating the cache every pixel.
            let scale = fitted.width() / LOGICAL_SIZE.x;
            let extra = ((area.size() / scale - LOGICAL_SIZE) / 16.).ceil() * 16.;
            canvas_size = [
                (LOGICAL_SIZE.x + extra.x.max(0.)) as u32,
                (LOGICAL_SIZE.y + extra.y.max(0.)) as u32,
            ];
            image_rect = egui::Rect::from_center_size(
                area.center(),
                egui::vec2(canvas_size[0] as f32, canvas_size[1] as f32) * scale,
            );
        }
        // Quarter-scale buckets avoid rerendering on every resize pixel. A small
        // downsampling margin keeps text and diagonals smooth at fractional DPI
        // without the former unconditional 2–4x supersampling cost.
        let raster_scale_120 =
            ((image_rect.width() * ui.ctx().pixels_per_point() / canvas_size[0] as f32 * 1.25 * 4.)
                .ceil() as u32
                * 30)
                .clamp(60, 480);
        let key = PreviewKey {
            tool: tool.into(),
            profile,
            raster_scale_120,
            canvas_size,
            inputs: preview_inputs(values, tool, profile),
        };
        self.request(key);
        if self.pending {
            // The native event loop honors repaint deadlines. Polling only while
            // a render is active also works without a cross-thread Wayland wakeup.
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        let painter = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
        if tool != "text" {
            let cell = image_rect.width() / canvas_size[0] as f32 * 16.;
            let first_x = ((area.left() - image_rect.left()) / cell).floor() as i32;
            let first_y = ((area.top() - image_rect.top()) / cell).floor() as i32;
            for y in first_y..=((area.bottom() - image_rect.top()) / cell).ceil() as i32 {
                for x in first_x..=((area.right() - image_rect.left()) / cell).ceil() as i32 {
                    let shade = if (x + y).rem_euclid(2) == 0 { 38 } else { 43 };
                    let tile = egui::Rect::from_min_size(
                        image_rect.min + egui::vec2(x as f32 * cell, y as f32 * cell),
                        egui::Vec2::splat(cell),
                    )
                    .intersect(area);
                    painter.rect_filled(
                        tile,
                        0.,
                        egui::Color32::from_rgb(shade, shade + 2, shade + 3),
                    );
                }
            }
        }
        if let Some(texture) = &self.texture {
            painter
                .with_clip_rect(area.intersect(ui.clip_rect()))
                .image(
                    texture.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    egui::Color32::WHITE,
                );
            if tool == "text" {
                paint_text_selection(&painter, image_rect);
            }
        } else if let Some(error) = &self.error {
            painter.text(
                frame.center(),
                egui::Align2::CENTER_CENTER,
                format!("Preview unavailable: {error}"),
                egui::FontId::proportional(12.),
                egui::Color32::LIGHT_GRAY,
            );
        }
        crate::test_geometry::record(ui.ctx(), "Preview frame", frame);
        if self.pending && self.texture.is_none() {
            let bounds = egui::Rect::from_center_size(frame.center(), egui::vec2(170., 40.));
            let mut loading = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
            ovenling_ui::loading(&mut loading, "Rendering preview…");
        }
        crate::test_geometry::record(ui.ctx(), "Preview image", image_rect);
    }
}

fn preview_frame(ui: &mut egui::Ui) -> egui::Rect {
    super::widgets::heading(ui, "Preview");
    let width = ui.available_width().max(0.);
    let preferred_height = (width * 0.86 + 8.).clamp(220., 960.);
    let height = ui.available_height().min(preferred_height).max(0.);
    let (frame, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
    painter.rect_filled(frame, 6., super::chrome::PREVIEW);
    painter.rect_stroke(
        frame,
        6.,
        egui::Stroke::new(1.0_f32, ui.visuals().widgets.inactive.bg_stroke.color),
        egui::StrokeKind::Inside,
    );
    frame
}

fn fitted_image_rect(frame: egui::Rect) -> egui::Rect {
    let scale = (frame.width() / LOGICAL_SIZE.x)
        .min(frame.height() / LOGICAL_SIZE.y)
        .max(0.);
    egui::Rect::from_center_size(frame.center(), LOGICAL_SIZE * scale)
}

fn paint_text_selection(painter: &egui::Painter, image_rect: egui::Rect) {
    let box_rect = egui::Rect::from_min_max(
        image_rect.min
            + egui::vec2(
                40. / 380. * image_rect.width(),
                80. / 340. * image_rect.height(),
            ),
        image_rect.min
            + egui::vec2(
                340. / 380. * image_rect.width(),
                260. / 340. * image_rect.height(),
            ),
    );
    let accent = super::chrome::ACCENT;
    painter.extend(egui::Shape::dashed_line(
        &[
            box_rect.left_top(),
            box_rect.right_top(),
            box_rect.right_bottom(),
            box_rect.left_bottom(),
            box_rect.left_top(),
        ],
        egui::Stroke::new(1.0_f32, accent),
        4.,
        4.,
    ));
    for point in [
        box_rect.left_top(),
        box_rect.right_top(),
        box_rect.left_bottom(),
        box_rect.right_bottom(),
        box_rect.center_top(),
        box_rect.center_bottom(),
    ] {
        let handle = egui::Rect::from_center_size(point, egui::Vec2::splat(9.));
        painter.rect_filled(handle, 0., accent);
        painter.rect_stroke(
            handle,
            0.,
            egui::Stroke::new(1.0_f32, egui::Color32::WHITE),
            egui::StrokeKind::Inside,
        );
    }
}

fn paint_qr_example(ui: &egui::Ui, frame: egui::Rect, values: &Value) {
    let image = fitted_image_rect(frame.shrink(8.));
    if !image.is_positive() {
        return;
    }
    let color = values
        .get("tools")
        .and_then(|tools| tools.get("qr"))
        .and_then(|qr| qr.get("color"))
        .and_then(Value::as_str)
        .unwrap_or("#34d8ea");
    let [red, green, blue, alpha] = super::fields::color_bytes(color);
    let accent = egui::Color32::from_rgba_unmultiplied(red, green, blue, alpha);
    let painter = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
    let scale = image.width() / LOGICAL_SIZE.x;
    let code = egui::Rect::from_center_size(
        image.center() - egui::vec2(0., 30. * scale),
        egui::Vec2::splat(180. * scale),
    );
    painter.rect_filled(code, 2., egui::Color32::WHITE);
    // A real, fixed QR containing "Cookie Cutter"; no capture or decoder work is
    // needed to demonstrate the scanner's outline and selected-result marker.
    const MODULES: [&[u8; 21]; 21] = [
        b"111111101010101111111",
        b"100000100010101000001",
        b"101110100110001011101",
        b"101110101111101011101",
        b"101110101100101011101",
        b"100000101101001000001",
        b"111111101010101111111",
        b"000000001111100000000",
        b"100010111101011111001",
        b"110110011100111001010",
        b"001100100101011010110",
        b"001010010011110110011",
        b"010011111100100000011",
        b"000000001101001011011",
        b"111111101010010110110",
        b"100000100010010010010",
        b"101110101001100100000",
        b"101110100100001010011",
        b"101110100100000010100",
        b"100000100111010010000",
        b"111111101111100010001",
    ];
    let module = code.width() / 29.;
    for (y, row) in MODULES.iter().enumerate() {
        for (x, &value) in row.iter().enumerate() {
            if value == b'1' {
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        code.min + egui::vec2((x + 4) as f32 * module, (y + 4) as f32 * module),
                        egui::Vec2::splat(module),
                    ),
                    0.,
                    egui::Color32::BLACK,
                );
            }
        }
    }
    let marker = code.expand(10. * scale);
    for (corner, dx, dy) in [
        (marker.left_top(), 1., 1.),
        (marker.right_top(), -1., 1.),
        (marker.left_bottom(), 1., -1.),
        (marker.right_bottom(), -1., -1.),
    ] {
        let stroke = egui::Stroke::new(3. * scale, accent);
        // One joined path keeps translucent corners from blending twice where
        // the two scanner-marker arms meet.
        painter.add(egui::Shape::line(
            vec![
                corner + egui::vec2(dx * 18. * scale, 0.),
                corner,
                corner + egui::vec2(0., dy * 18. * scale),
            ],
            stroke,
        ));
    }
    let badge = egui::Rect::from_center_size(
        egui::pos2(code.center().x, code.bottom() + 35. * scale),
        egui::vec2(58. * scale, 26. * scale),
    );
    painter.rect_filled(badge, 4., accent);
    painter.text(
        badge.center(),
        egui::Align2::CENTER_CENTER,
        "QR 1",
        egui::FontId::proportional(13. * scale),
        egui::Color32::BLACK,
    );
    crate::test_geometry::record(ui.ctx(), "Preview image", image);
}

fn paint_padding_example(
    ui: &egui::Ui,
    painter: &egui::Painter,
    screen: egui::Rect,
    region: egui::Rect,
    editor: &Value,
) {
    if !screen.is_positive() || !region.is_positive() {
        return;
    }
    let padding = (screen.width().min(screen.height()) * 0.08).min(32.);
    let padded = region.expand(padding).intersect(screen);
    let configured_color = |key, default| {
        let [r, g, b, a] =
            super::fields::color_bytes(editor.get(key).and_then(Value::as_str).unwrap_or(default));
        egui::Color32::from_rgba_unmultiplied(r, g, b, a)
    };
    let background = configured_color("padding_background_color", "#00bedc30");
    let outline = configured_color("padding_outline_color", "#00cde6");
    // Fill only the added area, with disjoint bands so translucent corners
    // blend once and the selected region keeps its original appearance.
    for band in [
        egui::Rect::from_min_max(padded.min, egui::pos2(padded.right(), region.top())),
        egui::Rect::from_min_max(egui::pos2(padded.left(), region.bottom()), padded.max),
        egui::Rect::from_min_max(
            egui::pos2(padded.left(), region.top()),
            region.left_bottom(),
        ),
        egui::Rect::from_min_max(
            region.right_top(),
            egui::pos2(padded.right(), region.bottom()),
        ),
    ] {
        painter.rect_filled(band, 0., background);
    }
    if outline.a() > 0 {
        let points = [
            padded.left_top(),
            padded.right_top(),
            padded.right_bottom(),
            padded.left_bottom(),
            padded.left_top(),
        ];
        for stroke in [
            egui::Stroke::new(
                3.0_f32,
                egui::Color32::from_black_alpha((150_u16 * u16::from(outline.a()) / 255) as u8),
            ),
            egui::Stroke::new(1.5_f32, outline),
        ] {
            painter.extend(egui::Shape::dashed_line(&points, stroke, 6., 4.));
        }
    }
    crate::test_geometry::record(ui.ctx(), "Preview padding", padded);
    crate::test_geometry::record(ui.ctx(), "Preview selection", region);
}

fn color(value: &HexColor, opacity: f64) -> Rgba {
    let bytes = super::fields::color_bytes(&value.0);
    Rgba {
        red: f32::from(bytes[0]) / 255.,
        green: f32::from(bytes[1]) / 255.,
        blue: f32::from(bytes[2]) / 255.,
        alpha: (f64::from(bytes[3]) / 255. * opacity) as f32,
    }
}

#[cfg(test)]
fn render(config: &Config, tool: &str, profile: u8, raster_scale: u32) -> Result<Image, String> {
    render_cancellable(
        config,
        tool,
        profile,
        raster_scale * 120,
        [380, 340],
        &AtomicBool::new(false),
    )
}

fn render_cancellable(
    config: &Config,
    tool: &str,
    profile: u8,
    raster_scale_120: u32,
    canvas_size: [u32; 2],
    cancel: &AtomicBool,
) -> Result<Image, String> {
    let presets = config.profiles.tools();
    let d = if profile == 0 {
        &config.tools
    } else {
        &presets[usize::from(profile - 1)]
    };
    let mut bounds: Rect<Local> = Rect::from_xywh(0., 0., 300., 180.).map_err(|e| e.to_string())?;
    let samples = vec![
        StrokeSample {
            position: Point::new(10., 90.),
            pressure: 1.,
            opacity: 1.,
        },
        StrokeSample {
            position: Point::new(65., 30.),
            pressure: 1.,
            opacity: 1.,
        },
        StrokeSample {
            position: Point::new(135., 130.),
            pressure: 1.,
            opacity: 1.,
        },
        StrokeSample {
            position: Point::new(250., 70.),
            pressure: 1.,
            opacity: 1.,
        },
    ];
    let payload = match tool {
        "pencil" => SceneObjectPayload::Pencil(PencilObject {
            samples,
            width: d.pencil.width,
            smoothing: d.pencil.smoothing,
            color: color(&d.pencil.color, d.pencil.opacity),
            cap: match d.pencil.cap {
                StrokeCap::Round => CapStyle::Round,
                StrokeCap::Square => CapStyle::Square,
            },
        }),
        "brush" => SceneObjectPayload::Brush(BrushObject {
            samples,
            size: d.brush.size,
            hardness: d.brush.hardness,
            color: color(&d.brush.color, d.brush.opacity),
        }),
        "rectangle" | "ellipse" | "star" | "heart" | "polygon" | "triangle" | "diamond"
        | "hexagon" => {
            let s = if tool == "ellipse" {
                &d.ellipse
            } else {
                &d.rectangle
            };
            SceneObjectPayload::Rectangle(ShapeStyle {
                shape: match tool {
                    "rectangle" => ShapeKind::Rectangle,
                    "star" => ShapeKind::Star,
                    "heart" => ShapeKind::Heart,
                    "polygon" => ShapeKind::Polygon,
                    "triangle" => ShapeKind::Triangle,
                    "diamond" => ShapeKind::Diamond,
                    "hexagon" => ShapeKind::Hexagon,
                    _ => s.shape,
                },
                sides: s.sides,
                stroke_color: color(&s.stroke_color, s.stroke_opacity),
                stroke_width: s.stroke_width,
                fill_color: color(&s.fill_color, s.fill_opacity),
                corner_radius: s.corner_radius,
            })
        }
        "arrow" => {
            bounds = Rect::from_xywh(0., 0., 300., 220.).map_err(|e| e.to_string())?;
            SceneObjectPayload::Arrow(ArrowObject {
                start: Point::new(20., 190.),
                end: Point::new(260., 30.),
                stroke_color: color(&d.arrow.color, d.arrow.opacity),
                stroke_width: d.arrow.stroke_width,
                head_size: d.arrow.head_size,
                start_head: d.arrow.start_head_style,
                end_head: d.arrow.head_style,
                end_color: Some(color(
                    d.arrow.end_color.as_ref().unwrap_or(&d.arrow.color),
                    d.arrow.end_opacity.unwrap_or(d.arrow.opacity),
                )),
                end_head_size: d.arrow.end_head_size,
                end_stroke_width: d.arrow.end_stroke_width,
            })
        }
        "step" => {
            bounds = Rect::from_xywh(100., 70., d.step.diameter, d.step.diameter)
                .map_err(|e| e.to_string())?;
            SceneObjectPayload::Step(StepObject {
                profile,
                label: config.editor.step_counter_start,
                fill_color: color(&d.step.fill_color, 1.),
                text_color: color(&d.step.text_color, 1.),
                start: None,
            })
        }
        "text" => SceneObjectPayload::Text(TextObject {
            text: "Your text here".into(),
            font_family: d.text.font_family.clone(),
            resolved_faces: Vec::new(),
            font_size: d.text.font_size,
            wrap_width: Some(300.),
            box_height: Some(180.),
            alignment: d.text.alignment,
            vertical_alignment: d.text.vertical_alignment,
            weight: d.text.weight,
            color: color(&d.text.color, d.text.opacity),
        }),
        "highlight" => SceneObjectPayload::Highlight {
            opacity: d.highlight.opacity,
            corner_radius: d.highlight.corner_radius,
        },
        "blur_highlight" => SceneObjectPayload::BlurHighlight {
            radius: d.blur_highlight.radius,
            corner_radius: d.blur_highlight.corner_radius,
        },
        "blur" => SceneObjectPayload::Blur {
            radius: d.blur.radius,
        },
        "pixelate" => SceneObjectPayload::Pixelate {
            block_size: d.pixelate.block_size,
            phase_x: 0.,
            phase_y: 0.,
        },
        "strong_blur" => SceneObjectPayload::StrongBlur {
            radius: d.strong_blur.radius.max(d.blur.radius * 4.).min(1_024.),
            seed: 1,
        },
        "strong_pixelate" => SceneObjectPayload::StrongPixelate {
            block_size: d
                .strong_pixelate
                .block_size
                .max(d.pixelate.block_size * 4.)
                .min(1_024.),
            seed: 1,
        },
        "eraser" => SceneObjectPayload::Brush(BrushObject {
            samples,
            size: d.eraser.width,
            hardness: d.eraser.hardness,
            color: Rgba {
                red: 0.15,
                green: 0.16,
                blue: 0.17,
                alpha: 1.,
            },
        }),
        "smart_censor" => SceneObjectPayload::SmartCensor,
        _ => return Err("Unsupported tool.".into()),
    };
    let payload = if tool == "ellipse" {
        if let SceneObjectPayload::Rectangle(style) = payload {
            SceneObjectPayload::Ellipse(style)
        } else {
            return Err("Invalid ellipse preview.".into());
        }
    } else {
        payload
    };
    let mut document =
        EditorDocument::from_config(&Config::default()).map_err(|e| e.to_string())?;
    // Keep the example at its original logical coordinates while extending its
    // captured background equally around the center for spotlight previews.
    let [logical_width, logical_height] = canvas_size.map(f64::from);
    let origin_x = (f64::from(LOGICAL_SIZE.x) - logical_width) / 2.;
    let origin_y = (f64::from(LOGICAL_SIZE.y) - logical_height) / 2.;
    let canvas =
        Rect::<GlobalLogical>::from_xywh(origin_x, origin_y, logical_width, logical_height)
            .map_err(|e| e.to_string())?;
    document.add_region(canvas).map_err(|e| e.to_string())?;
    document
        .add_object(
            SceneObject::new(Affine::new(1., 0., 0., 1., 40., 80.), bounds, payload)
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    let raster_scale = f64::from(raster_scale_120) / 120.;
    let width = (logical_width * raster_scale).ceil() as u32;
    let height = (logical_height * raster_scale).ceil() as u32;
    let output = OutputSnapshot::new(
        "preview",
        canvas,
        width,
        height,
        OutputTransform::Normal,
        raster_scale_120,
        ColorDescription::Srgb,
    )
    .map_err(|e| e.to_string())?;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    let effect = tool.contains("blur") || tool.contains("pixelate");
    for py in 0..height {
        if cancel.load(Ordering::Acquire) {
            return Err("Preview cancelled.".into());
        }
        for px in 0..width {
            let x = (origin_x + f64::from(px) / raster_scale).floor() as i32;
            let y = (origin_y + f64::from(py) / raster_scale).floor() as i32;
            let shade = if (x.div_euclid(16) + y.div_euclid(16)).rem_euclid(2) == 0 {
                38
            } else {
                43
            };
            let rgb = if effect && (x + y).rem_euclid(48) < 20 {
                [52, 140, 155]
            } else if tool == "text" {
                [26, 28, 29]
            } else {
                [shade, shade + 2, shade + 3]
            };
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    let capture = CapturedOutput::new(
        output.clone(),
        Image::from_rgba(width, height, pixels).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let plan = ExportPlanner::new(&Config::default().limits)
        .plan(&document.capture_regions, &[output])
        .map_err(|e| e.to_string())?;
    ReferenceRenderer
        .render_cancellable(&plan, &[capture], &document, cancel)
        .map_err(|e| e.to_string())
}

impl Preview {
    /// Representative capture and selection diagrams use native UI drawing,
    /// never screenshot pixels or changes to the real desktop.
    pub fn settings(&mut self, ui: &mut egui::Ui, values: &Value, category: &str) {
        use egui::{Color32, Rect as UiRect, Stroke, Vec2};
        let rect = preview_frame(ui);
        let painter = &ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let screen = rect.shrink2(Vec2::new(
            (rect.width() * 0.08).min(16.),
            (rect.height() * 0.15).min(36.),
        ));

        let sample = UiRect::from_center_size(screen.center(), screen.size() * 0.65);
        match category {
            "capture" => {
                let c = &values["capture"];
                let dim = c["dim_amount"].as_float().unwrap_or(0.35);
                // Only the example desktop is static. Match the selection to
                // its foreground window, keeping the image at its native aspect.
                let desktop = self.desktop.get_or_insert_with(|| {
                    let mut decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!(
                        "../../assets/settings/desktop.png"
                    )));
                    decoder.set_transformations(png::Transformations::EXPAND);
                    let mut reader = decoder.read_info().expect("bundled preview");
                    let mut rgb = vec![0; reader.output_buffer_size().expect("preview size")];
                    let info = reader.next_frame(&mut rgb).expect("preview pixels");
                    ui.ctx().load_texture(
                        "settings-desktop",
                        egui::ColorImage::from_rgb(
                            [info.width as usize, info.height as usize],
                            &rgb[..info.buffer_size()],
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
                let dimensions = desktop.size_vec2();
                let scale = ((rect.width() - 2.) / dimensions.x)
                    .min((rect.height() - 2.) / dimensions.y)
                    .max(0.);
                let screen = UiRect::from_center_size(rect.center(), dimensions * scale);
                let uv = UiRect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.));
                painter.image(desktop.id(), screen, uv, Color32::WHITE);
                painter.rect_filled(screen, 0., Color32::from_black_alpha((dim * 255.) as u8));
                let sample = UiRect::from_min_max(
                    screen.min + Vec2::new(247., 172.) * scale,
                    screen.min + Vec2::new(543., 380.) * scale,
                );
                painter
                    .with_clip_rect(sample.intersect(painter.clip_rect()))
                    .image(desktop.id(), screen, uv, Color32::WHITE);
                let accent = super::chrome::ACCENT;
                if c["easy_window_selection"].as_bool().unwrap_or(true) {
                    painter.rect_stroke(
                        sample,
                        2.,
                        Stroke::new(2.0_f32, accent),
                        egui::StrokeKind::Middle,
                    );
                }
                if c["easy_window_section_selection"].as_bool().unwrap_or(true) {
                    for pos in [
                        sample.left_top(),
                        sample.right_top(),
                        sample.left_bottom(),
                        sample.right_bottom(),
                    ] {
                        painter.rect(
                            UiRect::from_center_size(pos, Vec2::splat(8.)),
                            1.,
                            Color32::WHITE,
                            Stroke::new(1.5_f32, accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
                if values["rolling_pin"]["enable"].as_bool() == Some(true)
                    && c["include_rolling_pin"].as_bool().unwrap_or(false)
                {
                    let pin = UiRect::from_min_size(
                        screen.left_top() + Vec2::new(8., 8.),
                        Vec2::new(40., 28.),
                    );
                    painter.rect_filled(pin, 2., super::chrome::ACCENT);
                    crate::icons::paint(painter, pin.shrink(5.), "Pin", Color32::BLACK);
                }
                if c["include_cursor"].as_bool().unwrap_or(false) {
                    crate::icons::paint(
                        painter,
                        UiRect::from_center_size(
                            sample.right_bottom() - Vec2::splat(18.),
                            Vec2::splat(22.),
                        ),
                        "Select",
                        Color32::WHITE,
                    );
                }
            }
            "editor" => {
                painter.rect_filled(screen, 4., Color32::from_rgb(55, 61, 66));
                let e = &values["editor"];
                paint_padding_example(ui, painter, screen, sample, e);
                let selection = UiRect::from_center_size(
                    sample.center() + Vec2::new(0., sample.height() * 0.12),
                    sample.size() * Vec2::new(0.72, 0.45),
                );
                let speed = e["selection_animation_speed"]
                    .as_float()
                    .unwrap_or_default();
                for (bounds, key, speed) in [
                    (sample, "region_colors", 0.),
                    (selection, "selection_colors", speed),
                ] {
                    let colors: Vec<_> = e[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|text| HexColor(text.into()))
                        .collect();
                    let animate = speed != 0.
                        && colors.len() > 1
                        && ui.is_rect_visible(bounds)
                        && ovenling_ui::motion_duration(ui) > 0.;
                    let time = if animate {
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(33));
                        ui.input(|i| i.time as f32)
                    } else {
                        0.
                    };
                    crate::outline::selection_outline(
                        painter,
                        vec![
                            bounds.left_top(),
                            bounds.right_top(),
                            bounds.right_bottom(),
                            bounds.left_bottom(),
                        ],
                        &colors,
                        speed,
                        time,
                    );
                }
                let handle = e["handle_size"].as_float().unwrap_or(9.).clamp(1., 30.) as f32;
                for corner in [
                    sample.left_top(),
                    sample.right_top(),
                    sample.left_bottom(),
                    sample.right_bottom(),
                ] {
                    painter.rect_filled(
                        UiRect::from_center_size(corner, Vec2::splat(handle)),
                        1.,
                        super::chrome::ACCENT,
                    );
                }
                painter.text(
                    selection.center(),
                    egui::Align2::CENTER_CENTER,
                    "Selection",
                    egui::FontId::proportional(15.),
                    Color32::WHITE,
                );
                painter.text(
                    sample.center_top() + Vec2::new(0., sample.height() * 0.19),
                    egui::Align2::CENTER_CENTER,
                    "Region",
                    egui::FontId::proportional(16.),
                    Color32::WHITE,
                );
            }
            _ => {}
        }
        crate::test_geometry::record(ui.ctx(), "Preview frame", rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn show_frame(
        preview: &mut Preview,
        context: &egui::Context,
        values: &Value,
        tool: &str,
        size: egui::Vec2,
    ) -> (egui::FullOutput, egui::Rect) {
        let mut used = egui::Rect::NOTHING;
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    preview.show(ui, values, tool, 0);
                    used = ui.min_rect();
                });
            },
        );
        (output, used)
    }

    fn ready_frame(
        preview: &mut Preview,
        context: &egui::Context,
        values: &Value,
        tool: &str,
        size: egui::Vec2,
    ) -> egui::FullOutput {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (output, _) = show_frame(preview, context, values, tool, size);
            assert!(preview.error.is_none(), "{:?}", preview.error);
            if preview.texture.is_some() && !preview.pending {
                return output;
            }
            assert!(Instant::now() < deadline, "preview worker timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn first_frame_schedules_render_without_uploading_a_texture() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let values = Value::try_from(Config::default()).unwrap();
        show_frame(
            &mut preview,
            &context,
            &values,
            "rectangle",
            egui::vec2(400., 500.),
        );
        assert!(
            preview.texture.is_none(),
            "the GUI frame must not render synchronously"
        );
    }

    #[test]
    fn unrelated_setting_change_reuses_the_rendered_texture() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(Config::default()).unwrap();
        let size = egui::vec2(400., 500.);
        ready_frame(&mut preview, &context, &values, "rectangle", size);
        let texture = preview.texture.as_ref().expect("preview completes").id();
        values["capture"]["include_cursor"] = Value::Boolean(true);
        show_frame(&mut preview, &context, &values, "rectangle", size);
        assert_eq!(preview.texture.as_ref().unwrap().id(), texture);
    }

    #[test]
    fn short_pane_does_not_grow_to_the_previews_minimum_height() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let values = Value::try_from(Config::default()).unwrap();
        let (_, used) = show_frame(
            &mut preview,
            &context,
            &values,
            "rectangle",
            egui::vec2(640., 200.),
        );
        assert!(used.bottom() <= 200., "preview escaped its pane: {used:?}");
    }

    #[test]
    fn category_preview_stays_inside_a_short_pane() {
        for category in ["capture", "editor"] {
            let mut preview = Preview::default();
            let context = crate::ui_fonts::settings_context();
            let values = Value::try_from(Config::default()).unwrap();
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640., 200.),
                    )),
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        preview.settings(ui, &values, category);
                        assert!(
                            ui.min_rect().bottom() <= 200.,
                            "{category} grew beyond its pane: {:?}",
                            ui.min_rect()
                        );
                    });
                },
            );
        }
    }

    #[test]
    fn image_mesh_fits_the_short_pane_and_its_clip_rect() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let values = Value::try_from(Config::default()).unwrap();
        let output = ready_frame(
            &mut preview,
            &context,
            &values,
            "rectangle",
            egui::vec2(640., 200.),
        );
        let texture = preview.texture.as_ref().unwrap().id();
        let image = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture => {
                    Some((mesh.calc_bounds(), shape.clip_rect))
                }
                _ => None,
            })
            .expect("image mesh");
        assert!(
            image.1.contains_rect(image.0),
            "image exceeds its preview clip: {image:?}"
        );
        assert!(
            egui::Rect::from_min_max(egui::pos2(8., 8.), egui::pos2(632., 192.))
                .contains_rect(image.0)
        );
    }

    #[test]
    fn fractional_density_preview_stays_sharp_without_excess_supersampling() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        context.set_pixels_per_point(1.25);
        let values = Value::try_from(Config::default()).unwrap();
        let output = ready_frame(
            &mut preview,
            &context,
            &values,
            "rectangle",
            egui::vec2(400., 500.),
        );
        let texture = preview.texture.as_ref().unwrap();
        let image_width = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture.id() => {
                    Some(mesh.calc_bounds().width())
                }
                _ => None,
            })
            .expect("image mesh");
        let displayed_pixels = image_width * output.pixels_per_point;
        assert_eq!(output.pixels_per_point, 1.25);
        assert!(texture.size()[0] as f32 >= displayed_pixels);
        assert!(texture.size()[0] as f32 <= (displayed_pixels * 1.6).ceil());
    }

    #[test]
    fn revisiting_a_tool_reuses_its_cached_texture() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let values = Value::try_from(Config::default()).unwrap();
        let size = egui::vec2(400., 500.);
        ready_frame(&mut preview, &context, &values, "rectangle", size);
        let rectangle = preview.texture.as_ref().unwrap().id();
        ready_frame(&mut preview, &context, &values, "ellipse", size);
        show_frame(&mut preview, &context, &values, "rectangle", size);
        assert!(!preview.pending);
        assert_eq!(preview.texture.as_ref().unwrap().id(), rectangle);
    }

    #[test]
    fn dependent_settings_refresh_step_and_strong_previews() {
        for (tool, section, field, value) in [
            ("step", "editor", "step_counter_start", Value::Integer(5)),
            ("strong_blur", "blur", "radius", Value::Float(24.)),
            (
                "strong_pixelate",
                "pixelate",
                "block_size",
                Value::Float(24.),
            ),
        ] {
            let mut preview = Preview::default();
            let context = crate::ui_fonts::settings_context();
            let mut values = Value::try_from(Config::default()).unwrap();
            let size = egui::vec2(400., 500.);
            ready_frame(&mut preview, &context, &values, tool, size);
            let before = preview.texture.as_ref().unwrap().id();
            if section == "editor" {
                values[section][field] = value;
            } else {
                values["tools"][section][field] = value;
            }
            ready_frame(&mut preview, &context, &values, tool, size);
            assert_ne!(
                preview.texture.as_ref().unwrap().id(),
                before,
                "stale {tool} preview"
            );
        }
    }

    #[test]
    fn newer_requests_replace_stale_worker_results() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(Config::default()).unwrap();
        let size = egui::vec2(400., 500.);
        let mut uploads = Vec::new();
        for color in ["#f95b51", "#f1c34b", "#5cd391"] {
            values["tools"]["rectangle"]["fill_color"] = Value::String(color.into());
            values["tools"]["rectangle"]["fill_opacity"] = Value::Float(1.);
            uploads.extend(
                show_frame(&mut preview, &context, &values, "rectangle", size)
                    .0
                    .textures_delta
                    .set,
            );
        }
        let output = ready_frame(&mut preview, &context, &values, "rectangle", size);
        uploads.extend(output.textures_delta.set);
        let texture = preview.texture.as_ref().unwrap().id();
        let image = uploads
            .iter()
            .find_map(|(id, delta)| {
                if *id == texture {
                    let egui::ImageData::Color(image) = &delta.image;
                    Some(image)
                } else {
                    None
                }
            })
            .expect("the final request uploads its texture");
        assert_eq!(
            image[(image.size[0] / 2, image.size[1] / 2)],
            egui::Color32::from_rgb(92, 211, 145)
        );
    }

    #[test]
    fn qr_preview_paints_the_configured_scanner_color_with_alpha() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(Config::default()).unwrap();
        values["tools"]["qr"]["color"] = Value::String("#f1956380".into());
        values["profiles"]["3"]["qr"]["color"] = Value::String("#1122ff".into());
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 500.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| preview.show(ui, &values, "qr", 3));
            },
        );
        let expected = egui::Color32::from_rgba_unmultiplied(241, 149, 99, 128);
        assert!(
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == expected)
            }),
            "scanner example omitted its configured marker color"
        );
    }

    #[test]
    fn translucent_qr_corners_cover_the_join_once() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(Config::default()).unwrap();
        values["tools"]["qr"]["color"] = Value::String("#e8101080".into());
        let (output, _) = show_frame(
            &mut preview,
            &context,
            &values,
            "qr",
            egui::vec2(400., 500.),
        );
        let code = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == egui::Color32::WHITE && rect.rect.width() > 100. =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .expect("QR code background");
        let scale = code.width() / 180.;
        let point = code.min + egui::vec2(-9.69 * scale, -9.53 * scale);
        let accent = egui::Color32::from_rgba_unmultiplied(232, 16, 16, 128);
        let mut layers = 0;
        for primitive in context.tessellate(output.shapes, output.pixels_per_point) {
            let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive else {
                continue;
            };
            for triangle in mesh.indices.chunks_exact(3) {
                let vertices = [triangle[0], triangle[1], triangle[2]]
                    .map(|index| mesh.vertices[index as usize]);
                if vertices.iter().all(|vertex| vertex.color != accent) {
                    continue;
                }
                let [a, b, c] = vertices.map(|vertex| vertex.pos);
                let cross = |a: egui::Vec2, b: egui::Vec2| a.x * b.y - a.y * b.x;
                let sides = [
                    cross(b - a, point - a),
                    cross(c - b, point - b),
                    cross(a - c, point - c),
                ];
                if sides.iter().all(|value| *value > 0.) || sides.iter().all(|value| *value < 0.) {
                    layers += 1;
                }
            }
        }
        assert_eq!(layers, 1, "the translucent QR join must have uniform alpha");
    }

    #[test]
    fn spotlight_background_covers_the_entire_preview_interior() {
        for tool in ["highlight", "blur_highlight"] {
            for size in [egui::vec2(400., 500.), egui::vec2(640., 200.)] {
                let mut preview = Preview::default();
                let context = crate::ui_fonts::settings_context();
                let values = Value::try_from(Config::default()).unwrap();
                let output = ready_frame(&mut preview, &context, &values, tool, size);
                let frame = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == super::super::chrome::PREVIEW => {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .expect("preview frame");
                let texture = preview.texture.as_ref().unwrap();
                let (image_bounds, image_clip) = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Mesh(mesh) if mesh.texture_id == texture.id() => {
                            Some((mesh.calc_bounds(), shape.clip_rect))
                        }
                        _ => None,
                    })
                    .expect("spotlight image");
                let visible_image = image_bounds.intersect(image_clip);
                assert!(
                    visible_image.contains_rect(frame.shrink(8.)),
                    "{tool} leaves part of the preview outside the rendered effect: {visible_image:?}"
                );
                let scale_x = image_bounds.width() / texture.size()[0] as f32;
                let scale_y = image_bounds.height() / texture.size()[1] as f32;
                assert!(
                    (scale_x - scale_y).abs() < 0.0001,
                    "{tool} stretched the source geometry: {scale_x} by {scale_y}"
                );
                let source = output
                    .textures_delta
                    .set
                    .iter()
                    .find_map(|(id, delta)| {
                        if *id == texture.id() {
                            let egui::ImageData::Color(image) = &delta.image;
                            Some(image)
                        } else {
                            None
                        }
                    })
                    .expect("rendered spotlight source");
                assert_eq!(
                    source[(source.size[0] / 2, source.size[1] / 2)],
                    egui::Color32::from_rgb(43, 45, 46),
                    "{tool} moved or changed the clear sample's center"
                );
                assert_eq!(source[(0, 0)].a(), 255);
            }
        }
    }

    #[test]
    fn resizing_spotlight_replaces_incompatible_geometry_and_reuses_cached_sizes() {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        let values = Value::try_from(Config::default()).unwrap();
        let original = egui::vec2(400., 500.);
        ready_frame(&mut preview, &context, &values, "highlight", original);
        let texture = preview.texture.as_ref().unwrap().id();
        show_frame(
            &mut preview,
            &context,
            &values,
            "highlight",
            egui::vec2(640., 200.),
        );
        assert!(
            preview.texture.is_none(),
            "the old canvas would be stretched while its replacement renders"
        );
        show_frame(&mut preview, &context, &values, "highlight", original);
        assert!(!preview.pending);
        assert_eq!(preview.texture.as_ref().unwrap().id(), texture);
    }

    fn category_frame(values: &Value, category: &str) -> egui::FullOutput {
        let mut preview = Preview::default();
        let context = crate::ui_fonts::settings_context();
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 500.),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    preview.settings(ui, values, category);
                });
            },
        )
    }

    #[test]
    fn editor_preview_uses_the_separate_selection_palette() {
        let mut values = Value::try_from(Config::default()).unwrap();
        let color = egui::Color32::from_rgb(15, 186, 76);
        for visible in [true, false] {
            values["editor"]["selection_colors"] = Value::Array(if visible {
                vec![Value::String("#0fba4c".into())]
            } else {
                vec![]
            });
            let output = category_frame(&values, "editor");
            assert_eq!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Path(path) if path.stroke.color == egui::epaint::ColorMode::Solid(color))), visible);
        }
    }

    #[test]
    fn editor_preview_draws_one_continuous_region_outline_in_palette_order() {
        let mut values = Value::try_from(Config::default()).unwrap();
        let palette = ["#fe090b80", "#07fb0d", "#0509ef", "#a16bc380"];
        let colors = [
            egui::Color32::from_rgba_unmultiplied(254, 9, 11, 128),
            egui::Color32::from_rgb(7, 251, 13),
            egui::Color32::from_rgb(5, 9, 239),
            egui::Color32::from_rgba_unmultiplied(161, 107, 195, 128),
        ];
        for count in [4, 1, 0] {
            values["editor"]["region_colors"] = Value::Array(
                palette[..count]
                    .iter()
                    .map(|text| Value::String((*text).into()))
                    .collect(),
            );
            let output = category_frame(&values, "editor");
            let paths: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Path(path)
                        if colors.iter().any(|color| {
                            path.stroke.color == egui::epaint::ColorMode::Solid(*color)
                        }) =>
                    {
                        Some(path)
                    }
                    _ => None,
                })
                .collect();
            if count == 0 {
                assert!(
                    paths.is_empty(),
                    "an empty palette must hide the region outline"
                );
                continue;
            }
            assert!(
                !paths.is_empty(),
                "region colors must draw a shared perimeter, not concentric rectangles"
            );
            if count == 1 {
                assert_eq!(paths.len(), 1, "one color must form one solid outline");
            }
            for (index, path) in paths.iter().enumerate() {
                assert_eq!(
                    path.stroke.color,
                    egui::epaint::ColorMode::Solid(colors[index % count]),
                    "all colors, including alpha, must repeat in palette order"
                );
                assert_eq!(path.stroke.width, 1.);
            }
            for pair in paths.windows(2) {
                assert_eq!(
                    pair[0].points.last(),
                    pair[1].points.first(),
                    "the pattern must continue across corners"
                );
            }
            assert_eq!(
                paths.last().unwrap().points.last(),
                paths[0].points.first(),
                "the region outline must close"
            );
        }
    }

    #[test]
    fn editor_padding_preview_uses_configured_alpha_once_and_leaves_selection_clear() {
        let context = crate::ui_fonts::settings_context();
        let mut values = Value::try_from(Config::default()).unwrap();
        values["editor"]["padding_background_color"] = Value::String("#ab157b80".into());
        values["editor"]["padding_outline_color"] = Value::String("#15d383a0".into());
        let screen = egui::Rect::from_min_max(egui::pos2(20., 20.), egui::pos2(380., 340.));
        let region = egui::Rect::from_min_max(egui::pos2(100., 90.), egui::pos2(300., 270.));
        let output = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                paint_padding_example(ui, ui.painter(), screen, region, &values["editor"]);
            });
        });
        let fill = egui::Color32::from_rgba_unmultiplied(0xab, 0x15, 0x7b, 0x80);
        let bands: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == fill => Some(rect.rect),
                _ => None,
            })
            .collect();
        assert_eq!(bands.len(), 4);
        for (index, band) in bands.iter().enumerate() {
            assert!(screen.contains_rect(*band));
            assert!(!band.shrink(0.1).intersects(region));
            for other in &bands[index + 1..] {
                assert!(
                    !band.shrink(0.1).intersects(*other),
                    "translucent corners blend more than once"
                );
            }
        }
        let outline = egui::Color32::from_rgba_unmultiplied(0x15, 0xd3, 0x83, 0xa0);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::LineSegment { stroke, .. } if stroke.color == outline)));
        let visible = category_frame(&values, "editor");
        assert!(visible.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(rect) if rect.fill == fill)));
        values["editor"]["padding_background_color"] = Value::String("#00000000".into());
        values["editor"]["padding_outline_color"] = Value::String("#00000000".into());
        let hidden = category_frame(&values, "editor");
        assert!(!hidden.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(rect) if rect.fill == fill)));
    }

    #[test]
    fn capture_preview_demonstrates_dimming_with_select_all_enabled() {
        let mut values = Value::try_from(Config::default()).unwrap();
        values["capture"]["select_all_screens_by_default"] = Value::Boolean(true);
        values["capture"]["dim_amount"] = Value::Float(0.5);
        let output = category_frame(&values, "capture");
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Rect(rect)
                if rect.fill == egui::Color32::from_black_alpha(127))
        }));
    }

    #[test]
    fn capture_preview_can_include_rolling_pin_images() {
        let mut values = Value::try_from(Config::default()).unwrap();
        let has_pin = |values: &Value| {
            category_frame(values, "capture").shapes.iter().any(|shape|
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == "\u{e259}"))
        };
        assert!(!has_pin(&values));
        values["capture"]["include_rolling_pin"] = Value::Boolean(true);
        assert!(!has_pin(&values));
        values["rolling_pin"]["enable"] = Value::Boolean(true);
        assert!(has_pin(&values));
    }

    #[test]
    fn strong_effects_have_distinct_default_previews() {
        let config = Config::default();
        for (ordinary, strong) in [("blur", "strong_blur"), ("pixelate", "strong_pixelate")] {
            let ordinary_pixels = render(&config, ordinary, 0, 1).unwrap();
            let strong_pixels = render(&config, strong, 0, 1).unwrap();
            assert!(
                ordinary_pixels.as_rgba() != strong_pixels.as_rgba(),
                "{ordinary} and {strong} render the same pixels"
            );
        }
    }

    #[test]
    fn strong_previews_match_the_editor_prototypes_effective_strength() {
        for (ordinary, configured, effective) in
            [(12., 12., 48.), (12., 64., 64.), (300., 12., 1_024.)]
        {
            let mut config = Config::default();
            config.tools.blur.radius = ordinary;
            config.tools.strong_blur.radius = configured;
            config.tools.pixelate.block_size = ordinary;
            config.tools.strong_pixelate.block_size = configured;
            let blur = render(&config, "strong_blur", 0, 1).unwrap();
            let pixelate = render(&config, "strong_pixelate", 0, 1).unwrap();
            config.tools.blur.radius = 1.;
            config.tools.strong_blur.radius = effective;
            config.tools.pixelate.block_size = effective;
            assert!(blur.as_rgba() == render(&config, "strong_blur", 0, 1).unwrap().as_rgba());
            assert!(pixelate.as_rgba() == render(&config, "pixelate", 0, 1).unwrap().as_rgba());
        }
    }

    #[test]
    fn shape_alias_previews_show_the_selected_shape_without_changing_defaults() {
        let config = Config::default();
        let before = config.clone();
        let rectangle = render(&config, "rectangle", 0, 1).unwrap();
        for tool in ["star", "heart", "polygon", "triangle", "diamond", "hexagon"] {
            let image = render(&config, tool, 0, 1).unwrap();
            assert!(
                image.as_rgba() != rectangle.as_rgba(),
                "{tool} showed a rectangle"
            );
        }
        assert_eq!(config, before);
    }

    #[test]
    fn shape_aliases_use_rectangle_appearance_defaults() {
        let mut config = Config::default();
        config.tools.rectangle.fill_color = HexColor("#117ad3".into());
        config.tools.rectangle.fill_opacity = 1.;
        config.tools.rectangle.stroke_opacity = 0.;
        config.tools.ellipse.fill_color = HexColor("#e83f72".into());
        config.tools.ellipse.fill_opacity = 1.;
        for tool in [
            "rectangle",
            "star",
            "heart",
            "polygon",
            "triangle",
            "diamond",
            "hexagon",
        ] {
            let image = render(&config, tool, 0, 1).unwrap();
            assert_eq!(
                image.pixel(190, 170),
                Some([17, 122, 211, 255]),
                "{tool} ignored the configured rectangle fill"
            );
        }
        assert_eq!(
            render(&config, "ellipse", 0, 1).unwrap().pixel(190, 170),
            Some([232, 63, 114, 255])
        );
    }

    #[test]
    fn rectangle_page_previews_a_rectangle_when_shared_shape_default_differs() {
        let mut config = Config::default();
        let rectangle = render(&config, "rectangle", 0, 1).unwrap();
        config.tools.rectangle.shape = cookie_cutter_core::config::ShapeKind::Heart;
        let selected_rectangle = render(&config, "rectangle", 0, 1).unwrap();
        assert!(
            rectangle.as_rgba() == selected_rectangle.as_rgba(),
            "Rectangle page inherited the shared Heart default"
        );
    }

    #[test]
    fn smart_censor_preview_uses_the_real_effect() {
        let image = render(&Config::default(), "smart_censor", 0, 1).unwrap();
        assert_eq!(image.pixel(120, 140), image.pixel(200, 200));
        assert_ne!(image.pixel(120, 140), image.pixel(0, 0));
    }

    #[test]
    #[ignore = "opt-in preview render diagnostic; no timing assertions"]
    fn profile_preview_rendering() {
        let config = Config::default();
        let values = Value::try_from(&config).unwrap();
        let started = Instant::now();
        let text = toml::to_string(&values).unwrap();
        let serialized = started.elapsed();
        let started = Instant::now();
        Config::from_toml(&text).unwrap();
        eprintln!(
            "settings serialization={serialized:?}, validation={:?}",
            started.elapsed()
        );
        for scale in [1, 2, 3] {
            for tool in [
                "rectangle",
                "text",
                "blur",
                "strong_blur",
                "pixelate",
                "strong_pixelate",
                "blur_highlight",
            ] {
                let started = Instant::now();
                let image = render(&config, tool, 0, scale).unwrap();
                let elapsed = started.elapsed();
                let started = Instant::now();
                let _color = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width() as usize, image.height() as usize],
                    image.as_rgba(),
                );
                eprintln!(
                    "{tool} scale={scale}: render={elapsed:?}, upload preparation={:?}",
                    started.elapsed()
                );
                if let Some(directory) = std::env::var_os("COOKIE_CUTTER_PREVIEW_FIXTURES") {
                    std::fs::create_dir_all(&directory).unwrap();
                    std::fs::write(
                        std::path::Path::new(&directory).join(format!("{tool}-{scale}.png")),
                        cookie_cutter_render::encode_png(&image).unwrap(),
                    )
                    .unwrap();
                }
            }
        }
        for density in [1., 1.25] {
            for tool in [
                "rectangle",
                "text",
                "blur",
                "strong_blur",
                "pixelate",
                "strong_pixelate",
                "blur_highlight",
            ] {
                let mut preview = Preview::default();
                let context = crate::ui_fonts::settings_context();
                context.set_pixels_per_point(density);
                let size = egui::vec2(400., 500.);
                let started = Instant::now();
                show_frame(&mut preview, &context, &values, tool, size);
                let gui_frame = started.elapsed();
                ready_frame(&mut preview, &context, &values, tool, size);
                let ready = started.elapsed();
                let started = Instant::now();
                for _ in 0..100 {
                    show_frame(&mut preview, &context, &values, tool, size);
                }
                let cached_frame = started.elapsed() / 100;
                eprintln!(
                    "GUI {tool} density={density}: first frame={gui_frame:?}, ready={ready:?}, cached frame={cached_frame:?}, raster={:?}",
                    preview.texture.as_ref().unwrap().size()
                );
            }
        }
    }

    #[test]
    fn high_density_preview_preserves_logical_size_and_settings() {
        let config = Config::default();
        let before = config.clone();
        let normal = render(&config, "text", 0, 1).unwrap();
        let smooth = render(&config, "text", 0, 3).unwrap();
        assert_eq!(
            (smooth.width(), smooth.height()),
            (normal.width() * 3, normal.height() * 3)
        );
        assert_eq!(config, before);
        assert_eq!(smooth.pixel(0, 0), Some([26, 28, 29, 255]));
    }
}
