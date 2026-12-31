#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, TryLockError, atomic::AtomicBool},
};

use cookie_cutter_core::{
    Local, Point, Rect, TextAlignment, TextWeight,
    scene::{Rgba, TextObject},
};
use cosmic_text::{
    Affinity, Align, Attrs, Buffer, Cursor, Family, FontSystem, LayoutGlyph, LayoutRun, Metrics,
    Shaping, Weight, Wrap, fontdb,
};
#[cfg(any(windows, test))]
use cosmic_text::{PhysicalGlyph, SwashCache, SwashContent, SwashImage};
#[cfg(not(windows))]
use pango::{FontDescription, WrapMode};
use unicode_segmentation::UnicodeSegmentation;

use crate::RenderError;
use crate::reference::{NEVER_CANCELLED, RenderCancellation};

const LINE_HEIGHT_SCALE: f32 = 9.0 / 7.0;
const MAX_RASTER_SCALE: f64 = 4.0;
const MAX_RASTER_FONT_SIZE: f64 = 1_024.0;
const MAX_LAYOUT_EXTENT: f64 = 1_048_576.0;
const MAX_MEASURED_FONT_SIZE: f64 = 2_048.0;
const MAX_RESOLVED_FACE_COUNT: usize = 256;
const MAX_RESOLVED_FACE_BYTES: usize = 64 * 1_024;
#[cfg(any(windows, test))]
const GLYPH_RASTER_PADDING_PIXELS: u64 = 8;
// Swash allocates an output image, bitmap/color-layer scratch, and Zeno's
// scan-conversion cells. This deliberately loose multiplier also covers Vec
// growth above logical lengths. Geometry metadata is charged separately by
// command count, with a fixed allowance for the scaler's small caches.
#[cfg(any(windows, test))]
const SWASH_RASTER_BYTES_PER_PIXEL: u64 = 128;
#[cfg(any(windows, test))]
const SWASH_OUTLINE_BYTES_PER_COMMAND: u64 = 128;
#[cfg(any(windows, test))]
const SWASH_FIXED_WORKING_BYTES: u64 = 256 * 1_024;

static TEXT_ENGINE: OnceLock<Mutex<TextEngine>> = OnceLock::new();

fn text_family(name: &str) -> Family<'_> {
    #[cfg(windows)]
    match name {
        "sans-serif" => return Family::SansSerif,
        "serif" => return Family::Serif,
        "monospace" => return Family::Monospace,
        _ => {}
    }
    Family::Name(name)
}

const fn cosmic_alignment(alignment: TextAlignment) -> Align {
    match alignment {
        TextAlignment::Left => Align::Left,
        TextAlignment::Center => Align::Center,
        TextAlignment::Right => Align::Right,
    }
}

const fn cosmic_weight(weight: TextWeight) -> Weight {
    match weight {
        TextWeight::Light => Weight::LIGHT,
        TextWeight::Normal => Weight::NORMAL,
        TextWeight::Medium => Weight::MEDIUM,
        TextWeight::Semibold => Weight::SEMIBOLD,
        TextWeight::Bold => Weight::BOLD,
        TextWeight::Black => Weight::BLACK,
    }
}

#[cfg(not(windows))]
const fn pango_alignment(alignment: TextAlignment) -> pango::Alignment {
    match alignment {
        TextAlignment::Left => pango::Alignment::Left,
        TextAlignment::Center => pango::Alignment::Center,
        TextAlignment::Right => pango::Alignment::Right,
    }
}

#[cfg(not(windows))]
const fn pango_weight(weight: TextWeight) -> pango::Weight {
    match weight {
        TextWeight::Light => pango::Weight::Light,
        TextWeight::Normal => pango::Weight::Normal,
        TextWeight::Medium => pango::Weight::Medium,
        TextWeight::Semibold => pango::Weight::Semibold,
        TextWeight::Bold => pango::Weight::Bold,
        TextWeight::Black => pango::Weight::Heavy,
    }
}

/// Bounded logical metrics produced by the same shaping engine used for
/// preview and export.
#[derive(Debug, Clone, PartialEq)]
pub struct TextMeasurement {
    /// Local width of the retained text box. Fixed-width text preserves its
    /// requested wrap width; auto-width text follows the widest shaped run.
    pub width: f64,
    /// Local height required by all shaped runs, including bounded breathing
    /// room for glyph bearings at the box edges.
    pub height: f64,
    /// Stable PostScript face identities encountered in first-use order.
    pub resolved_faces: Vec<String>,
}

/// Visual side of a shaped cluster associated with a caret position.
///
/// The byte offset alone is ambiguous at soft-wrap and bidirectional run
/// boundaries. Retaining this affinity lets a pointer hit round-trip to the
/// same visual caret without exposing `cosmic-text` types to callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextCaretAffinity {
    #[default]
    Before,
    After,
}

/// A stable document-wide UTF-8 byte position in one text object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextCaretPosition {
    pub byte_offset: usize,
    pub affinity: TextCaretAffinity,
}

impl TextCaretPosition {
    #[must_use]
    pub const fn new(byte_offset: usize, affinity: TextCaretAffinity) -> Self {
        Self {
            byte_offset,
            affinity,
        }
    }
}

/// Shaped object-local caret and visual-line geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextCaretGeometry {
    /// Grapheme-clamped global UTF-8 byte position represented by this caret.
    pub position: TextCaretPosition,
    /// Thin object-local caret rectangle, kept inside the supplied text bounds.
    pub caret_rect: Rect<Local>,
    /// Full object-local width and shaped height of the caret's visual line.
    pub line_rect: Rect<Local>,
}

/// Shapes text without rasterizing glyphs and returns bounded logical metrics.
///
/// The process-wide font database is initialized once, so a live session does
/// not observe font-directory changes between preview and export. `None`
/// means the bounded cosmic-text path was unavailable and the caller should
/// retain its conservative fontless fallback.
///
/// # Errors
///
/// This non-cancellable entry point only propagates renderer failures if the
/// shared text engine cannot be acquired.
pub fn measure_text(
    text: &TextObject,
    maximum_text_bytes: usize,
) -> Result<Option<TextMeasurement>, RenderError> {
    measure_text_cancellable(text, maximum_text_bytes, &NEVER_CANCELLED)
}

/// Cancellable form of [`measure_text`].
///
/// # Errors
///
/// Returns [`RenderError::Cancelled`] when `cancel` is set before or during
/// bounded shaping.
pub fn measure_text_cancellable(
    text: &TextObject,
    maximum_text_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Option<TextMeasurement>, RenderError> {
    let cancel = RenderCancellation::new(cancel);
    let mut engine = lock_text_engine(&cancel)?;
    measure_text_with_engine(text, maximum_text_bytes, &mut engine, &cancel)
}

/// Hit-tests an object-local point against shaped text.
///
/// The returned byte offset is global within `text.text`, never line-local,
/// and is clamped to an extended Unicode grapheme boundary. `None` means that
/// the bounded shaping path or a usable font was unavailable; callers may then
/// retain a conservative fontless fallback.
///
/// # Errors
///
/// This non-cancellable entry point only propagates renderer failures if the
/// shared text engine cannot be acquired.
pub fn hit_test_text(
    text: &TextObject,
    bounds: Rect<Local>,
    point: Point<Local>,
    maximum_text_bytes: usize,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    hit_test_text_cancellable(text, bounds, point, maximum_text_bytes, &NEVER_CANCELLED)
}

/// Cancellable form of [`hit_test_text`].
///
/// # Errors
///
/// Returns [`RenderError::Cancelled`] when `cancel` is set before or during
/// bounded shaping, cluster traversal, or hit testing.
pub fn hit_test_text_cancellable(
    text: &TextObject,
    bounds: Rect<Local>,
    point: Point<Local>,
    maximum_text_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    let cancel = RenderCancellation::new(cancel);
    let mut engine = lock_text_engine(&cancel)?;
    hit_test_text_with_engine(
        text,
        bounds,
        point,
        maximum_text_bytes,
        &mut engine,
        &cancel,
    )
}

/// Resolves a document-wide UTF-8 position to shaped object-local geometry.
///
/// Positions inside a grapheme cluster are moved to the nearest extended
/// grapheme boundary, with an earlier boundary winning an exact tie. `None`
/// has the same fontless/unavailable meaning as [`hit_test_text`].
///
/// # Errors
///
/// This non-cancellable entry point only propagates renderer failures if the
/// shared text engine cannot be acquired.
pub fn text_caret_geometry(
    text: &TextObject,
    bounds: Rect<Local>,
    position: TextCaretPosition,
    maximum_text_bytes: usize,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    text_caret_geometry_cancellable(text, bounds, position, maximum_text_bytes, &NEVER_CANCELLED)
}

/// Cancellable form of [`text_caret_geometry`].
///
/// # Errors
///
/// Returns [`RenderError::Cancelled`] when `cancel` is set before or during
/// bounded shaping, cluster traversal, or geometry resolution.
pub fn text_caret_geometry_cancellable(
    text: &TextObject,
    bounds: Rect<Local>,
    position: TextCaretPosition,
    maximum_text_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    let cancel = RenderCancellation::new(cancel);
    let mut engine = lock_text_engine(&cancel)?;
    text_caret_geometry_with_engine(
        text,
        bounds,
        position,
        maximum_text_bytes,
        &mut engine,
        &cancel,
    )
}

#[derive(Debug)]
pub(crate) struct TextLayout {
    backend: TextBackend,
}

#[derive(Debug)]
enum TextBackend {
    #[cfg(not(windows))]
    Pango(PangoTextLayout),
    #[cfg(any(windows, test))]
    Cosmic(CosmicTextLayout),
    Fallback {
        layout: FallbackTextLayout,
        color: [u8; 4],
    },
}

#[cfg(not(windows))]
struct PangoTextLayout {
    pixels: cairo::ImageSurfaceDataOwned,
    width: usize,
    height: usize,
    origin: Point<Local>,
    raster_scale: f64,
}

#[cfg(not(windows))]
impl std::fmt::Debug for PangoTextLayout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PangoTextLayout")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("origin", &self.origin)
            .field("raster_scale", &self.raster_scale)
            .finish_non_exhaustive()
    }
}

#[cfg(any(windows, test))]
#[derive(Debug)]
struct CosmicTextLayout {
    pixels: Box<[u8]>,
    width: usize,
    height: usize,
    origin: Point<Local>,
    raster_scale: f64,
    #[cfg(test)]
    runs: Vec<ShapedRun>,
    #[cfg(test)]
    resolved_faces: BTreeSet<String>,
}

#[cfg(test)]
#[derive(Debug)]
struct ShapedRun {
    rtl: bool,
    glyphs: Vec<ShapedGlyph>,
}

#[cfg(test)]
#[derive(Debug)]
struct ShapedGlyph {
    start: usize,
    end: usize,
    x: f32,
    glyph_id: u16,
}

#[derive(Debug)]
struct TextEngine {
    // Font discovery, parsed font data, and shaping state are process-wide.
    // Raster images and Swash raster scratch must never be stored here.
    font_system: FontSystem,
    #[cfg(test)]
    swash_raster_calls: usize,
}

impl TextLayout {
    #[cfg(test)]
    pub(crate) fn new(
        text: &TextObject,
        bounds: Rect<Local>,
        raster_scale: f64,
        maximum_raster_bytes: u64,
    ) -> Self {
        Self::new_cancellable(
            text,
            bounds,
            raster_scale,
            maximum_raster_bytes,
            &RenderCancellation::new(&NEVER_CANCELLED),
        )
        .expect("the non-cancellable text renderer cannot be cancelled")
    }

    pub(crate) fn new_cancellable(
        text: &TextObject,
        bounds: Rect<Local>,
        raster_scale: f64,
        maximum_raster_bytes: u64,
        cancel: &RenderCancellation<'_>,
    ) -> Result<Self, RenderError> {
        cancel.checkpoint()?;
        #[cfg(not(windows))]
        let raster =
            PangoTextLayout::shape(text, bounds, raster_scale, maximum_raster_bytes, cancel)?
                .map(TextBackend::Pango);
        #[cfg(windows)]
        let raster = {
            let mut engine = lock_text_engine(cancel)?;
            CosmicTextLayout::shape(
                text,
                bounds,
                raster_scale,
                maximum_raster_bytes,
                &mut engine,
                cancel,
            )?
            .map(TextBackend::Cosmic)
        };
        Self::from_raster(text, bounds, raster, cancel)
    }

    fn from_raster(
        text: &TextObject,
        bounds: Rect<Local>,
        raster: Option<TextBackend>,
        cancel: &RenderCancellation<'_>,
    ) -> Result<Self, RenderError> {
        let backend = match raster {
            Some(layout) => layout,
            None => TextBackend::Fallback {
                layout: FallbackTextLayout::new_cancellable(
                    &text.text,
                    bounds,
                    text.font_size,
                    text.wrap_width,
                    text.alignment,
                    text.weight,
                    cancel,
                )?,
                color: rgba_bytes(text.color),
            },
        };
        Ok(Self { backend })
    }

    #[cfg(test)]
    fn new_with_engine(
        text: &TextObject,
        bounds: Rect<Local>,
        raster_scale: f64,
        maximum_raster_bytes: u64,
        engine: &mut TextEngine,
    ) -> Self {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let raster = CosmicTextLayout::shape(
            text,
            bounds,
            raster_scale,
            maximum_raster_bytes,
            engine,
            &cancel,
        )
        .unwrap()
        .map(TextBackend::Cosmic);
        Self::from_raster(text, bounds, raster, &cancel).unwrap()
    }

    pub(crate) fn pixel(&self, point: Point<Local>) -> Option<[u8; 4]> {
        match &self.backend {
            #[cfg(not(windows))]
            TextBackend::Pango(layout) => layout.pixel(point),
            #[cfg(any(windows, test))]
            TextBackend::Cosmic(layout) => layout.pixel(point),
            TextBackend::Fallback { layout, color } => layout.pixel_is_set(point).then_some(*color),
        }
    }
}

#[cfg(not(windows))]
impl PangoTextLayout {
    fn shape(
        text: &TextObject,
        bounds: Rect<Local>,
        raster_scale: f64,
        maximum_raster_bytes: u64,
        cancel: &RenderCancellation<'_>,
    ) -> Result<Option<Self>, RenderError> {
        cancel.checkpoint()?;
        let raster_scale = raster_scale.clamp(1.0, MAX_RASTER_SCALE);
        let Some(font_size) = scaled_metric(text.font_size, raster_scale, MAX_RASTER_FONT_SIZE)
        else {
            return Ok(None);
        };
        let Some(width) = raster_extent(bounds.width(), raster_scale) else {
            return Ok(None);
        };
        let Some(height) = raster_extent(bounds.height(), raster_scale) else {
            return Ok(None);
        };
        let Some(raster_bytes) = checked_layout_raster_bytes(width, height, maximum_raster_bytes)
        else {
            return Ok(None);
        };
        let (Ok(width_i32), Ok(height_i32)) = (i32::try_from(width), i32::try_from(height)) else {
            return Ok(None);
        };
        let Ok(stride) = cairo::Format::ARgb32.stride_for_width(width as u32) else {
            return Ok(None);
        };
        let Ok(surface) = cairo::ImageSurface::create_for_data(
            vec![0_u8; raster_bytes],
            cairo::Format::ARgb32,
            width_i32,
            height_i32,
            stride,
        ) else {
            return Ok(None);
        };
        let Ok(context) = cairo::Context::new(&surface) else {
            return Ok(None);
        };
        let layout = pangocairo::functions::create_layout(&context);
        let mut description = FontDescription::new();
        description.set_family(&text.font_family);
        description.set_absolute_size(f64::from(font_size) * f64::from(pango::SCALE));
        description.set_weight(pango_weight(text.weight));
        layout.set_font_description(Some(&description));
        layout.set_alignment(pango_alignment(text.alignment));
        layout.set_spacing(
            (f64::from(font_size) * f64::from(LINE_HEIGHT_SCALE - 1.0) * f64::from(pango::SCALE))
                .round() as i32,
        );
        layout.set_text(&text.text);
        if let Some(wrap_width) = text.wrap_width {
            let scaled_width = wrap_width * raster_scale * f64::from(pango::SCALE);
            if !scaled_width.is_finite()
                || scaled_width <= 0.0
                || scaled_width > f64::from(i32::MAX)
            {
                return Ok(None);
            }
            layout.set_width(scaled_width.round() as i32);
            layout.set_wrap(WrapMode::WordChar);
        } else {
            layout.set_width(-1);
        }
        cancel.checkpoint()?;
        let color = rgba_bytes(text.color);
        context.set_source_rgba(
            f64::from(color[0]) / 255.0,
            f64::from(color[1]) / 255.0,
            f64::from(color[2]) / 255.0,
            f64::from(color[3]) / 255.0,
        );
        context.move_to(
            0.,
            text.vertical_alignment
                .offset(height as f64, f64::from(layout.pixel_size().1)),
        );
        pangocairo::functions::show_layout(&context, &layout);
        context.target().flush();
        cancel.checkpoint()?;
        drop(layout);
        drop(context);
        let Ok(mut pixels) = surface.take_data() else {
            return Ok(None);
        };
        // Cairo ARGB32 is native-endian premultiplied data. The reference
        // renderer consumes straight RGBA, so normalize it once here.
        for row in pixels.chunks_exact_mut(stride as usize).take(height) {
            cancel.checkpoint()?;
            for pixel in row[..width * 4].chunks_exact_mut(4) {
                let alpha = pixel[3];
                let red = unpremultiply(pixel[2], alpha);
                let green = unpremultiply(pixel[1], alpha);
                let blue = unpremultiply(pixel[0], alpha);
                pixel.copy_from_slice(&[red, green, blue, alpha]);
            }
        }
        Ok(Some(Self {
            pixels,
            width,
            height,
            origin: bounds.min,
            raster_scale,
        }))
    }

    fn pixel(&self, point: Point<Local>) -> Option<[u8; 4]> {
        let x = ((point.x - self.origin.x) * self.raster_scale).floor();
        let y = ((point.y - self.origin.y) * self.raster_scale).floor();
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (x, y) = (x as i64, y as i64);
        if x < 0
            || y < 0
            || x >= i64::try_from(self.width).ok()?
            || y >= i64::try_from(self.height).ok()?
        {
            return None;
        }
        let offset = usize::try_from(y)
            .ok()?
            .checked_mul(self.width)?
            .checked_add(usize::try_from(x).ok()?)?
            .checked_mul(4)?;
        let pixel = self.pixels.get(offset..offset.checked_add(4)?)?;
        (pixel[3] != 0).then_some([pixel[0], pixel[1], pixel[2], pixel[3]])
    }
}

#[cfg(not(windows))]
fn unpremultiply(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else {
        ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
    }
}

#[cfg(any(windows, test))]
impl CosmicTextLayout {
    fn shape(
        text: &TextObject,
        bounds: Rect<Local>,
        raster_scale: f64,
        maximum_raster_bytes: u64,
        engine: &mut TextEngine,
        cancel: &RenderCancellation<'_>,
    ) -> Result<Option<Self>, RenderError> {
        cancel.checkpoint()?;
        if engine.font_system.db().is_empty() {
            return Ok(None);
        }
        let raster_scale = raster_scale.clamp(1.0, MAX_RASTER_SCALE);
        let Some(font_size) = scaled_metric(text.font_size, raster_scale, MAX_RASTER_FONT_SIZE)
        else {
            return Ok(None);
        };
        let line_height = font_size * LINE_HEIGHT_SCALE;
        let Some(clip_width) = raster_extent(bounds.width(), raster_scale) else {
            return Ok(None);
        };
        let Some(clip_height) = raster_extent(bounds.height(), raster_scale) else {
            return Ok(None);
        };
        let Some(raster_bytes) =
            checked_layout_raster_bytes(clip_width, clip_height, maximum_raster_bytes)
        else {
            return Ok(None);
        };
        let wrap_width = match text.wrap_width {
            Some(width) => {
                let Some(width) = scaled_metric(width, raster_scale, MAX_LAYOUT_EXTENT) else {
                    return Ok(None);
                };
                Some(width)
            }
            None => None,
        };
        let attrs = Attrs::new()
            .family(text_family(&text.font_family))
            .weight(cosmic_weight(text.weight));
        let mut buffer = Buffer::new(
            &mut engine.font_system,
            Metrics::new(font_size, line_height),
        );
        buffer.set_wrap(
            &mut engine.font_system,
            if wrap_width.is_some() {
                Wrap::WordOrGlyph
            } else {
                Wrap::None
            },
        );
        buffer.set_size(
            &mut engine.font_system,
            wrap_width,
            Some(clip_height as f32),
        );
        buffer.set_text(
            &mut engine.font_system,
            &text.text,
            &attrs,
            Shaping::Advanced,
            Some(cosmic_alignment(text.alignment)),
        );
        cancel.checkpoint()?;
        buffer.shape_until_scroll(&mut engine.font_system, true);
        cancel.checkpoint()?;

        // Apply the same line metrics and alignment as cursor hit testing,
        // expressed in physical pixels for this raster.
        let run_height = buffer
            .layout_runs()
            .map(|run| f64::from(run.line_top + run.line_height))
            .fold(0., f64::max);
        let baseline_offset =
            text.vertical_alignment
                .offset(bounds.height() * raster_scale, run_height) as f32;
        let mut missing_glyph = false;
        let mut shaped_glyph = false;
        let mut rasterized_glyph = false;
        #[cfg(test)]
        let mut runs = Vec::new();
        #[cfg(test)]
        let mut resolved_faces = BTreeSet::new();
        for run in buffer.layout_runs() {
            cancel.checkpoint()?;
            #[cfg(test)]
            let mut run_glyphs = Vec::new();
            for glyph in run.glyphs {
                cancel.checkpoint()?;
                shaped_glyph = true;
                let cluster = run.text.get(glyph.start..glyph.end).unwrap_or_default();
                if glyph.glyph_id == 0 && cluster_requires_glyph(cluster) {
                    missing_glyph = true;
                }
                #[cfg(test)]
                {
                    if let Some(face) = engine.font_system.db().face(glyph.font_id) {
                        resolved_faces.insert(face.post_script_name.clone());
                    }
                    run_glyphs.push(ShapedGlyph {
                        start: glyph.start,
                        end: glyph.end,
                        x: glyph.x,
                        glyph_id: glyph.glyph_id,
                    });
                }
                let physical = glyph.physical((0.0, run.line_y + baseline_offset), 1.0);
                let requires_glyph = cluster_requires_glyph(cluster);
                let image = match checked_glyph_image(
                    engine,
                    &physical,
                    requires_glyph,
                    maximum_raster_bytes,
                    cancel,
                )? {
                    CheckedGlyphImage::Raster(image) => Some(image),
                    CheckedGlyphImage::Empty => None,
                    CheckedGlyphImage::Fallback => return Ok(None),
                };
                rasterized_glyph |= image.is_some();
                drop(image);
                if glyph.glyph_id == 0 && requires_glyph {
                    return Ok(None);
                }
            }
            #[cfg(test)]
            runs.push(ShapedRun {
                rtl: run.rtl,
                glyphs: run_glyphs,
            });
        }
        if missing_glyph || (!shaped_glyph && text.text.chars().any(visible_character)) {
            return Ok(None);
        }

        if !rasterized_glyph {
            return Ok(Some(Self {
                pixels: Box::default(),
                width: 0,
                height: 0,
                origin: bounds.min,
                raster_scale,
                #[cfg(test)]
                runs,
                #[cfg(test)]
                resolved_faces,
            }));
        }

        // The first pass above proves that every glyph raster fits its one
        // export-sized allowance before this dense clipped raster exists.
        // A fresh Swash context is used for every glyph below, so its image
        // and scratch allocations are released before the next glyph.
        cancel.checkpoint()?;
        let mut pixels = vec![0_u8; raster_bytes].into_boxed_slice();
        cancel.checkpoint()?;
        for run in buffer.layout_runs() {
            cancel.checkpoint()?;
            for glyph in run.glyphs {
                cancel.checkpoint()?;
                let cluster = run.text.get(glyph.start..glyph.end).unwrap_or_default();
                let physical = glyph.physical((0.0, run.line_y + baseline_offset), 1.0);
                let image = match checked_glyph_image(
                    engine,
                    &physical,
                    cluster_requires_glyph(cluster),
                    maximum_raster_bytes,
                    cancel,
                )? {
                    CheckedGlyphImage::Raster(image) => image,
                    CheckedGlyphImage::Empty => continue,
                    CheckedGlyphImage::Fallback => return Ok(None),
                };
                if !raster_image(
                    &image,
                    (physical.x, physical.y),
                    rgba_bytes(text.color),
                    (clip_width, clip_height),
                    &mut pixels,
                    cancel,
                )? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(Self {
            pixels,
            width: clip_width,
            height: clip_height,
            origin: bounds.min,
            raster_scale,
            #[cfg(test)]
            runs,
            #[cfg(test)]
            resolved_faces,
        }))
    }

    fn pixel(&self, point: Point<Local>) -> Option<[u8; 4]> {
        let x = ((point.x - self.origin.x) * self.raster_scale).floor();
        let y = ((point.y - self.origin.y) * self.raster_scale).floor();
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let x = x as i64;
        let y = y as i64;
        if x < 0
            || y < 0
            || x >= i64::try_from(self.width).ok()?
            || y >= i64::try_from(self.height).ok()?
        {
            return None;
        }
        let x = usize::try_from(x).ok()?;
        let y = usize::try_from(y).ok()?;
        let offset = y.checked_mul(self.width)?.checked_add(x)?.checked_mul(4)?;
        let pixel = self.pixels.get(offset..offset.checked_add(4)?)?;
        (pixel[3] != 0).then_some([pixel[0], pixel[1], pixel[2], pixel[3]])
    }
}

impl TextEngine {
    fn system() -> Self {
        let mut database = fontdb::Database::new();
        load_font_directories(&mut database, system_font_directories());
        set_generic_families(&mut database);
        Self {
            font_system: FontSystem::new_with_locale_and_db(system_locale(), database),
            #[cfg(test)]
            swash_raster_calls: 0,
        }
    }

    #[cfg(test)]
    fn fontless() -> Self {
        Self {
            font_system: FontSystem::new_with_locale_and_db(
                "en-US".to_owned(),
                fontdb::Database::new(),
            ),
            swash_raster_calls: 0,
        }
    }
}

fn measure_text_with_engine(
    text: &TextObject,
    maximum_text_bytes: usize,
    engine: &mut TextEngine,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<TextMeasurement>, RenderError> {
    cancel.checkpoint()?;
    if text.text.len() > maximum_text_bytes || engine.font_system.db().is_empty() {
        return Ok(None);
    }
    let Some(font_size) = scaled_metric(text.font_size, 1.0, MAX_MEASURED_FONT_SIZE) else {
        return Ok(None);
    };
    let line_height = font_size * LINE_HEIGHT_SCALE;
    let wrap_width = match text.wrap_width {
        Some(width) => {
            let Some(width) = scaled_metric(width, 1.0, MAX_LAYOUT_EXTENT) else {
                return Ok(None);
            };
            Some(width)
        }
        None => None,
    };
    let attrs = Attrs::new()
        .family(text_family(&text.font_family))
        .weight(cosmic_weight(text.weight));
    let mut buffer = Buffer::new(
        &mut engine.font_system,
        Metrics::new(font_size, line_height),
    );
    buffer.set_wrap(
        &mut engine.font_system,
        if wrap_width.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        },
    );
    buffer.set_size(&mut engine.font_system, wrap_width, None);
    buffer.set_text(
        &mut engine.font_system,
        &text.text,
        &attrs,
        Shaping::Advanced,
        Some(cosmic_alignment(text.alignment)),
    );
    cancel.checkpoint()?;
    buffer.shape_until_scroll(&mut engine.font_system, true);
    cancel.checkpoint()?;

    let mut widest_run = 0.0_f32;
    let mut content_height = line_height;
    let mut resolved_faces = Vec::new();
    let mut seen_faces = BTreeSet::new();
    let mut resolved_face_bytes = 0_usize;
    let mut visited_glyphs = 0_usize;
    // Advanced shaping may split one Unicode scalar into a small number of
    // positioned glyphs. Four per UTF-8 input byte is deliberately generous
    // while retaining a hard work bound.
    let maximum_glyphs = text.text.len().saturating_mul(4).max(1);
    for run in buffer.layout_runs() {
        cancel.checkpoint()?;
        widest_run = widest_run.max(run.line_w);
        content_height = content_height.max(run.line_top + run.line_height);
        for glyph in run.glyphs {
            cancel.checkpoint()?;
            visited_glyphs = visited_glyphs.saturating_add(1);
            // A shaped glyph count greater than the UTF-8 byte length would
            // violate the bounded-work assumption used by this public API.
            if visited_glyphs > maximum_glyphs {
                return Ok(None);
            }
            let cluster = run.text.get(glyph.start..glyph.end).unwrap_or_default();
            if glyph.glyph_id == 0 && cluster_requires_glyph(cluster) {
                return Ok(None);
            }
            let Some(face) = engine.font_system.db().face(glyph.font_id) else {
                return Ok(None);
            };
            let identity = face.post_script_name.as_str();
            if seen_faces.contains(identity) {
                continue;
            }
            let Some(total_bytes) = resolved_face_bytes.checked_add(identity.len()) else {
                return Ok(None);
            };
            if seen_faces.len() == MAX_RESOLVED_FACE_COUNT || total_bytes > MAX_RESOLVED_FACE_BYTES
            {
                return Ok(None);
            }
            let identity = identity.to_owned().into_boxed_str().into_string();
            seen_faces.insert(identity.clone());
            resolved_faces.push(identity);
            resolved_face_bytes = total_bytes;
        }
    }

    let padding = f64::from(font_size) * 0.5;
    let minimum_width = f64::from(font_size);
    let minimum_height = f64::from(font_size) * 1.5;
    let width = wrap_width.map_or_else(
        || (f64::from(widest_run) + padding).max(minimum_width),
        f64::from,
    );
    let height = (f64::from(content_height) + padding).max(minimum_height);
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > MAX_LAYOUT_EXTENT
        || height > MAX_LAYOUT_EXTENT
    {
        return Ok(None);
    }
    Ok(Some(TextMeasurement {
        width,
        height,
        resolved_faces: resolved_faces.into_boxed_slice().into_vec(),
    }))
}

fn hit_test_text_with_engine(
    text: &TextObject,
    bounds: Rect<Local>,
    point: Point<Local>,
    maximum_text_bytes: usize,
    engine: &mut TextEngine,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    cancel.checkpoint()?;
    if !point.x.is_finite() || !point.y.is_finite() {
        return Ok(None);
    }
    let Some(buffer) = shape_cursor_buffer(text, bounds, maximum_text_bytes, engine, cancel)?
    else {
        return Ok(None);
    };
    let x = (point.x - bounds.min.x) as f32;
    let y = (point.y - bounds.min.y - cursor_vertical_offset(text, bounds, &buffer)) as f32;
    let Some(cursor) = hit_test_buffer(&buffer, x, y, cancel)? else {
        return Ok(None);
    };
    let Some(byte_offset) = cursor_global_offset(&buffer, cursor) else {
        return Ok(None);
    };
    let position = TextCaretPosition::new(
        clamp_grapheme_offset(&text.text, byte_offset, cancel)?,
        cursor.affinity.into(),
    );
    let Some(cursor) = cursor_for_position(&buffer, position) else {
        return Ok(None);
    };
    caret_geometry_for_cursor(&buffer, text, bounds, position, cursor, cancel)
}

fn text_caret_geometry_with_engine(
    text: &TextObject,
    bounds: Rect<Local>,
    position: TextCaretPosition,
    maximum_text_bytes: usize,
    engine: &mut TextEngine,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    cancel.checkpoint()?;
    let Some(buffer) = shape_cursor_buffer(text, bounds, maximum_text_bytes, engine, cancel)?
    else {
        return Ok(None);
    };
    let position = TextCaretPosition::new(
        clamp_grapheme_offset(&text.text, position.byte_offset, cancel)?,
        position.affinity,
    );
    let Some(cursor) = cursor_for_position(&buffer, position) else {
        return Ok(None);
    };
    caret_geometry_for_cursor(&buffer, text, bounds, position, cursor, cancel)
}

fn shape_cursor_buffer(
    text: &TextObject,
    bounds: Rect<Local>,
    maximum_text_bytes: usize,
    engine: &mut TextEngine,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<Buffer>, RenderError> {
    cancel.checkpoint()?;
    if text.text.len() > maximum_text_bytes
        || engine.font_system.db().is_empty()
        || bounds.is_empty()
        || ![bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y]
            .into_iter()
            .all(f64::is_finite)
    {
        return Ok(None);
    }
    let Some(font_size) = scaled_metric(text.font_size, 1.0, MAX_MEASURED_FONT_SIZE) else {
        return Ok(None);
    };
    let Some(clip_height) = scaled_metric(bounds.height(), 1.0, MAX_LAYOUT_EXTENT) else {
        return Ok(None);
    };
    if bounds.width() > MAX_LAYOUT_EXTENT {
        return Ok(None);
    }
    let wrap_width = match text.wrap_width {
        Some(width) => {
            let Some(width) = scaled_metric(width, 1.0, MAX_LAYOUT_EXTENT) else {
                return Ok(None);
            };
            Some(width)
        }
        None => None,
    };
    let attrs = Attrs::new()
        .family(text_family(&text.font_family))
        .weight(cosmic_weight(text.weight));
    let mut buffer = Buffer::new(
        &mut engine.font_system,
        Metrics::new(font_size, font_size * LINE_HEIGHT_SCALE),
    );
    buffer.set_wrap(
        &mut engine.font_system,
        if wrap_width.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        },
    );
    buffer.set_size(&mut engine.font_system, wrap_width, Some(clip_height));
    buffer.set_text(
        &mut engine.font_system,
        &text.text,
        &attrs,
        Shaping::Advanced,
        Some(cosmic_alignment(text.alignment)),
    );
    cancel.checkpoint()?;
    buffer.shape_until_scroll(&mut engine.font_system, true);
    cancel.checkpoint()?;

    let mut visited_glyphs = 0_usize;
    let maximum_glyphs = text.text.len().saturating_mul(4).max(1);
    for run in buffer.layout_runs() {
        cancel.checkpoint()?;
        for glyph in run.glyphs {
            cancel.checkpoint()?;
            visited_glyphs = visited_glyphs.saturating_add(1);
            if visited_glyphs > maximum_glyphs {
                return Ok(None);
            }
            let Some(cluster) = run.text.get(glyph.start..glyph.end) else {
                return Ok(None);
            };
            if (glyph.glyph_id == 0 && cluster_requires_glyph(cluster))
                || engine.font_system.db().face(glyph.font_id).is_none()
            {
                return Ok(None);
            }
        }
    }
    Ok(Some(buffer))
}

fn hit_test_buffer(
    buffer: &Buffer,
    x: f32,
    y: f32,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<Cursor>, RenderError> {
    if !x.is_finite() || !y.is_finite() {
        return Ok(None);
    }
    let mut selected = None;
    let mut nearest_distance = f32::INFINITY;
    for run in buffer.layout_runs() {
        cancel.checkpoint()?;
        let top = run.line_top;
        let bottom = top + run.line_height;
        if y >= top && y < bottom {
            selected = Some(run);
            break;
        }
        let distance = if y < top { top - y } else { y - bottom };
        if distance < nearest_distance {
            nearest_distance = distance;
            selected = Some(run);
        }
    }
    let Some(run) = selected else {
        return Ok(None);
    };
    let mut best = None;
    if !visit_caret_candidates(&run, cancel, |cursor, candidate_x| {
        let distance = (candidate_x - x).abs();
        if best.is_none_or(|(best_distance, _)| distance < best_distance) {
            best = Some((distance, cursor));
        }
    })? {
        return Ok(None);
    }
    Ok(best.map(|(_, cursor)| cursor))
}

fn caret_geometry_for_cursor(
    buffer: &Buffer,
    text: &TextObject,
    bounds: Rect<Local>,
    position: TextCaretPosition,
    cursor: Cursor,
    cancel: &RenderCancellation<'_>,
) -> Result<Option<TextCaretGeometry>, RenderError> {
    let offset = cursor_vertical_offset(text, bounds, buffer) as f32;
    let mut fallback = None;
    for run in buffer.layout_runs() {
        cancel.checkpoint()?;
        if run.line_i != cursor.line {
            continue;
        }
        let mut exact_x = None;
        if !visit_caret_candidates(&run, cancel, |candidate, x| {
            if candidate == cursor && exact_x.is_none() {
                exact_x = Some(x);
            } else if candidate.index == cursor.index && fallback.is_none() {
                fallback = Some((x, run.line_top, run.line_height));
            }
        })? {
            return Ok(None);
        }
        if let Some(x) = exact_x {
            return build_caret_geometry(
                text,
                bounds,
                position,
                x,
                run.line_top + offset,
                run.line_height,
            )
            .map(Some);
        }
    }
    let Some((x, line_top, line_height)) = fallback else {
        return Ok(None);
    };
    build_caret_geometry(text, bounds, position, x, line_top + offset, line_height).map(Some)
}

fn build_caret_geometry(
    text: &TextObject,
    bounds: Rect<Local>,
    position: TextCaretPosition,
    x: f32,
    line_top: f32,
    line_height: f32,
) -> Result<TextCaretGeometry, RenderError> {
    let unclipped_top = bounds.min.y + f64::from(line_top);
    let unclipped_bottom = unclipped_top + f64::from(line_height);
    let top = unclipped_top.max(bounds.min.y);
    let bottom = unclipped_bottom.min(bounds.max.y);
    if !top.is_finite() || !bottom.is_finite() || bottom <= top {
        return Err(RenderError::Core(
            cookie_cutter_core::CoreError::InvalidGeometry(
                "shaped caret line lies outside the text bounds",
            ),
        ));
    }
    let line_rect = Rect::from_min_max(
        Point::new(bounds.min.x, top),
        Point::new(bounds.max.x, bottom),
    )?;
    let caret_width = (text.font_size / 16.0).max(1.0).min(bounds.width());
    let caret_x = (bounds.min.x + f64::from(x)).clamp(bounds.min.x, bounds.max.x - caret_width);
    let caret_rect = Rect::from_xywh(caret_x, top, caret_width, bottom - top)?;
    Ok(TextCaretGeometry {
        position,
        caret_rect,
        line_rect,
    })
}

fn visit_caret_candidates(
    run: &LayoutRun<'_>,
    cancel: &RenderCancellation<'_>,
    mut visit: impl FnMut(Cursor, f32),
) -> Result<bool, RenderError> {
    if run.glyphs.is_empty() {
        visit(
            Cursor::new_with_affinity(run.line_i, 0, Affinity::Before),
            0.0,
        );
        return Ok(true);
    }
    for glyph in run.glyphs {
        cancel.checkpoint()?;
        let Some(cluster) = run.text.get(glyph.start..glyph.end) else {
            return Ok(false);
        };
        let mut grapheme_count = 0_usize;
        for _ in cluster.grapheme_indices(true) {
            cancel.checkpoint()?;
            grapheme_count = grapheme_count.saturating_add(1);
        }
        if grapheme_count == 0 {
            visit(
                Cursor::new_with_affinity(run.line_i, glyph.start, Affinity::After),
                glyph.x,
            );
            continue;
        }
        for (grapheme_index, (relative, _)) in cluster.grapheme_indices(true).enumerate() {
            cancel.checkpoint()?;
            let fraction = grapheme_index as f32 / grapheme_count as f32;
            let x = caret_x_in_glyph(glyph, fraction);
            visit(
                Cursor::new_with_affinity(
                    run.line_i,
                    glyph.start + relative,
                    if grapheme_index == 0 {
                        Affinity::After
                    } else {
                        Affinity::Before
                    },
                ),
                x,
            );
        }
        visit(
            Cursor::new_with_affinity(run.line_i, glyph.end, Affinity::Before),
            caret_x_in_glyph(glyph, 1.0),
        );
    }
    Ok(true)
}

fn caret_x_in_glyph(glyph: &LayoutGlyph, logical_fraction: f32) -> f32 {
    if glyph.level.is_rtl() {
        glyph.x + glyph.w * (1.0 - logical_fraction)
    } else {
        glyph.x + glyph.w * logical_fraction
    }
}

fn cursor_global_offset(buffer: &Buffer, cursor: Cursor) -> Option<usize> {
    let mut offset = 0_usize;
    for (line_index, line) in buffer.lines.iter().enumerate() {
        if line_index == cursor.line {
            if cursor.index > line.text().len() || !line.text().is_char_boundary(cursor.index) {
                return None;
            }
            return offset.checked_add(cursor.index);
        }
        offset = offset
            .checked_add(line.text().len())?
            .checked_add(line.ending().as_str().len())?;
    }
    None
}

fn cursor_for_position(buffer: &Buffer, position: TextCaretPosition) -> Option<Cursor> {
    let mut offset = 0_usize;
    for (line_index, line) in buffer.lines.iter().enumerate() {
        let text_end = offset.checked_add(line.text().len())?;
        if position.byte_offset <= text_end {
            let index = position.byte_offset.checked_sub(offset)?;
            if !line.text().is_char_boundary(index) {
                return None;
            }
            return Some(Cursor::new_with_affinity(
                line_index,
                index,
                position.affinity.into(),
            ));
        }
        offset = text_end.checked_add(line.ending().as_str().len())?;
    }
    None
}

fn clamp_grapheme_offset(
    text: &str,
    requested: usize,
    cancel: &RenderCancellation<'_>,
) -> Result<usize, RenderError> {
    let requested = requested.min(text.len());
    if requested == text.len() {
        return Ok(requested);
    }
    let mut before = 0_usize;
    let mut after = text.len();
    for (offset, _) in text.grapheme_indices(true) {
        cancel.checkpoint()?;
        if offset <= requested {
            before = offset;
        } else {
            after = offset;
            break;
        }
    }
    Ok(if requested - before <= after - requested {
        before
    } else {
        after
    })
}

impl From<Affinity> for TextCaretAffinity {
    fn from(value: Affinity) -> Self {
        match value {
            Affinity::Before => Self::Before,
            Affinity::After => Self::After,
        }
    }
}

impl From<TextCaretAffinity> for Affinity {
    fn from(value: TextCaretAffinity) -> Self {
        match value {
            TextCaretAffinity::Before => Self::Before,
            TextCaretAffinity::After => Self::After,
        }
    }
}

fn lock_text_engine(
    cancel: &RenderCancellation<'_>,
) -> Result<MutexGuard<'static, TextEngine>, RenderError> {
    cancel.checkpoint()?;
    let engine = TEXT_ENGINE.get_or_init(|| Mutex::new(TextEngine::system()));
    loop {
        cancel.checkpoint()?;
        match engine.try_lock() {
            Ok(engine) => return Ok(engine),
            Err(TryLockError::Poisoned(error)) => return Ok(error.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::yield_now(),
        }
    }
}

#[cfg(any(windows, test))]
enum CheckedGlyphImage {
    Raster(SwashImage),
    Empty,
    Fallback,
}

#[cfg(any(windows, test))]
fn checked_glyph_image(
    engine: &mut TextEngine,
    glyph: &PhysicalGlyph,
    requires_glyph: bool,
    maximum_raster_bytes: u64,
    cancel: &RenderCancellation<'_>,
) -> Result<CheckedGlyphImage, RenderError> {
    cancel.checkpoint()?;
    if !glyph_raster_fits_before_allocation(&mut engine.font_system, glyph, maximum_raster_bytes) {
        return Ok(CheckedGlyphImage::Fallback);
    }
    // Swash's scale context retains scratch allocations. Keeping it local
    // makes those allocations live only while this one glyph is rasterized;
    // no glyph bitmap or raster scratch survives in the process-wide engine.
    let image = {
        #[cfg(test)]
        {
            engine.swash_raster_calls += 1;
        }
        let mut swash_cache = SwashCache::new();
        debug_assert!(swash_cache.image_cache.is_empty());
        debug_assert!(swash_cache.outline_command_cache.is_empty());
        swash_cache.get_image_uncached(&mut engine.font_system, glyph.cache_key)
    };
    cancel.checkpoint()?;
    let Some(image) = image else {
        return Ok(if requires_glyph {
            CheckedGlyphImage::Fallback
        } else {
            CheckedGlyphImage::Empty
        });
    };
    let Some(expected_bytes) = checked_image_payload_bytes(&image) else {
        return Ok(CheckedGlyphImage::Fallback);
    };
    let Ok(allocated_bytes) = u64::try_from(image.data.capacity()) else {
        return Ok(CheckedGlyphImage::Fallback);
    };
    if image.data.len() != expected_bytes || allocated_bytes > maximum_raster_bytes {
        return Ok(CheckedGlyphImage::Fallback);
    }
    Ok(CheckedGlyphImage::Raster(image))
}

#[cfg(any(windows, test))]
fn glyph_raster_fits_before_allocation(
    font_system: &mut FontSystem,
    glyph: &PhysicalGlyph,
    maximum_raster_bytes: u64,
) -> bool {
    let Some(face_index) = font_system
        .db()
        .face(glyph.cache_key.font_id)
        .map(|face| face.index)
    else {
        return false;
    };
    let Some(font) = font_system.get_font(glyph.cache_key.font_id, glyph.cache_key.font_weight)
    else {
        return false;
    };
    let Ok(face) = ttf_parser::Face::parse(font.data(), face_index) else {
        return false;
    };
    let font_size = f64::from(f32::from_bits(glyph.cache_key.font_size_bits));
    if !font_size.is_finite() || font_size <= 0.0 {
        return false;
    }
    let units_per_em = u64::from(face.units_per_em());
    if units_per_em == 0 {
        return false;
    }
    let glyph_id = ttf_parser::GlyphId(glyph.cache_key.glyph_id);
    // Swash prefers COLR outlines over bitmap and monochrome sources. Their
    // layer graph can expand independently of one glyph's outline command
    // count, so fail closed to the allocation-free fallback for now.
    if face.is_color_glyph(glyph_id) {
        return false;
    }

    let bounds = face.global_bounding_box();
    let outline_width_units = i64::from(bounds.x_max)
        .saturating_sub(i64::from(bounds.x_min))
        .max(0) as u64;
    let outline_height_units = i64::from(bounds.y_max)
        .saturating_sub(i64::from(bounds.y_min))
        .max(0) as u64;
    let Some(mut width) = scaled_font_extent(outline_width_units, font_size, units_per_em) else {
        return false;
    };
    let Some(height) = scaled_font_extent(outline_height_units, font_size, units_per_em) else {
        return false;
    };
    if glyph
        .cache_key
        .flags
        .contains(cosmic_text::CacheKeyFlags::FAKE_ITALIC)
    {
        width = width.saturating_add(height / 2);
    }

    let bitmap_ppem = font_size.ceil().clamp(1.0, f64::from(u16::MAX)) as u16;
    if let Some(bitmap) = face.glyph_raster_image(glyph_id, bitmap_ppem) {
        let Some((bitmap_width, bitmap_height)) = checked_bitmap_extents(bitmap, font_size) else {
            return false;
        };
        width = width.max(bitmap_width);
        return checked_swash_working_set(
            width,
            height.max(bitmap_height),
            0,
            maximum_raster_bytes,
        );
    }

    let mut outline = OutlineCommandCounter::default();
    let _ = face.outline_glyph(glyph_id, &mut outline);
    checked_swash_working_set(width, height, outline.commands, maximum_raster_bytes)
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct OutlineCommandCounter {
    commands: u64,
}

#[cfg(any(windows, test))]
impl OutlineCommandCounter {
    fn add(&mut self) {
        self.commands = self.commands.saturating_add(1);
    }
}

#[cfg(any(windows, test))]
impl ttf_parser::OutlineBuilder for OutlineCommandCounter {
    fn move_to(&mut self, _x: f32, _y: f32) {
        self.add();
    }

    fn line_to(&mut self, _x: f32, _y: f32) {
        self.add();
    }

    fn quad_to(&mut self, _x1: f32, _y1: f32, _x: f32, _y: f32) {
        self.add();
    }

    fn curve_to(&mut self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _x: f32, _y: f32) {
        self.add();
    }

    fn close(&mut self) {
        self.add();
    }
}

#[cfg(any(windows, test))]
fn checked_bitmap_extents(
    bitmap: ttf_parser::RasterGlyphImage<'_>,
    font_size: f64,
) -> Option<(u64, u64)> {
    let (source_width, source_height) = match bitmap.format {
        ttf_parser::RasterImageFormat::PNG => png_dimensions(bitmap.data)?,
        _ => (u64::from(bitmap.width), u64::from(bitmap.height)),
    };
    let ppem = u64::from(bitmap.pixels_per_em);
    if source_width == 0 || source_height == 0 || ppem == 0 {
        return None;
    }
    let scaled_width = scaled_bitmap_extent(source_width, font_size, ppem)?;
    let scaled_height = scaled_bitmap_extent(source_height, font_size, ppem)?;
    Some((
        source_width.max(scaled_width),
        source_height.max(scaled_height),
    ))
}

#[cfg(any(windows, test))]
fn png_dimensions(data: &[u8]) -> Option<(u64, u64)> {
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if data.get(..8)? != PNG_SIGNATURE || data.get(12..16)? != b"IHDR" {
        return None;
    }
    let width = u64::from(u32::from_be_bytes(data.get(16..20)?.try_into().ok()?));
    let height = u64::from(u32::from_be_bytes(data.get(20..24)?.try_into().ok()?));
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(any(windows, test))]
fn scaled_bitmap_extent(source: u64, font_size: f64, ppem: u64) -> Option<u64> {
    let extent = (source as f64 * font_size / ppem as f64).ceil();
    if !extent.is_finite() || extent <= 0.0 || extent > u64::MAX as f64 {
        return None;
    }
    Some(extent as u64)
}

#[cfg(any(windows, test))]
fn scaled_font_extent(units: u64, font_size: f64, units_per_em: u64) -> Option<u64> {
    let extent = (units as f64 * font_size / units_per_em as f64).ceil();
    if !extent.is_finite() || extent < 0.0 || extent > u64::MAX as f64 {
        return None;
    }
    (extent as u64).checked_add(GLYPH_RASTER_PADDING_PIXELS)
}

#[cfg(any(windows, test))]
fn checked_swash_working_set(
    width: u64,
    height: u64,
    outline_commands: u64,
    maximum_raster_bytes: u64,
) -> bool {
    width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(SWASH_RASTER_BYTES_PER_PIXEL))
        .and_then(|bytes| {
            outline_commands
                .checked_mul(SWASH_OUTLINE_BYTES_PER_COMMAND)
                .and_then(|outline| bytes.checked_add(outline))
        })
        .and_then(|bytes| bytes.checked_add(SWASH_FIXED_WORKING_BYTES))
        .is_some_and(|bytes| bytes <= maximum_raster_bytes)
}

#[cfg(any(windows, test))]
fn raster_image(
    image: &SwashImage,
    glyph_position: (i32, i32),
    base_color: [u8; 4],
    clip_size: (usize, usize),
    pixels: &mut [u8],
    cancel: &RenderCancellation<'_>,
) -> Result<bool, RenderError> {
    let (glyph_x, glyph_y) = glyph_position;
    let (clip_width, clip_height) = clip_size;
    let Ok(width) = usize::try_from(image.placement.width) else {
        return Ok(false);
    };
    let Ok(height) = usize::try_from(image.placement.height) else {
        return Ok(false);
    };
    for off_y in 0..height {
        cancel.checkpoint()?;
        for off_x in 0..width {
            let x = i64::from(glyph_x)
                + i64::from(image.placement.left)
                + i64::try_from(off_x).unwrap_or(i64::MAX);
            let y = i64::from(glyph_y) - i64::from(image.placement.top)
                + i64::try_from(off_y).unwrap_or(i64::MAX);
            if x < 0
                || y < 0
                || usize::try_from(x).map_or(true, |x| x >= clip_width)
                || usize::try_from(y).map_or(true, |y| y >= clip_height)
            {
                continue;
            }
            let Some(source) = swash_pixel(image, width, off_x, off_y, base_color) else {
                continue;
            };
            let Ok(x) = usize::try_from(x) else {
                return Ok(false);
            };
            let Ok(y) = usize::try_from(y) else {
                return Ok(false);
            };
            let Some(offset) = y
                .checked_mul(clip_width)
                .and_then(|pixel| pixel.checked_add(x))
                .and_then(|pixel| pixel.checked_mul(4))
            else {
                return Ok(false);
            };
            let Some(destination) = pixels.get_mut(offset..offset.saturating_add(4)) else {
                return Ok(false);
            };
            let blended = crate::pipeline::blend_source_over(
                [
                    destination[0],
                    destination[1],
                    destination[2],
                    destination[3],
                ],
                source,
            );
            destination.copy_from_slice(&blended);
        }
    }
    Ok(true)
}

#[cfg(any(windows, test))]
fn checked_image_payload_bytes(image: &SwashImage) -> Option<usize> {
    let width = usize::try_from(image.placement.width).ok()?;
    let height = usize::try_from(image.placement.height).ok()?;
    let channels = match image.content {
        SwashContent::Mask => 1,
        SwashContent::Color | SwashContent::SubpixelMask => 4,
    };
    width.checked_mul(height)?.checked_mul(channels)
}

#[cfg(any(windows, test))]
fn swash_pixel(
    image: &SwashImage,
    width: usize,
    x: usize,
    y: usize,
    base_color: [u8; 4],
) -> Option<[u8; 4]> {
    let pixel = y.checked_mul(width)?.checked_add(x)?;
    let color = match image.content {
        SwashContent::Mask => {
            let coverage = *image.data.get(pixel)?;
            [
                base_color[0],
                base_color[1],
                base_color[2],
                multiply_alpha(coverage, base_color[3]),
            ]
        }
        SwashContent::Color => {
            let offset = pixel.checked_mul(4)?;
            [
                *image.data.get(offset)?,
                *image.data.get(offset + 1)?,
                *image.data.get(offset + 2)?,
                multiply_alpha(*image.data.get(offset + 3)?, base_color[3]),
            ]
        }
        SwashContent::SubpixelMask => {
            let offset = pixel.checked_mul(4)?;
            let coverage = *image
                .data
                .get(offset..offset + 3)?
                .iter()
                .max()
                .unwrap_or(&0);
            [
                base_color[0],
                base_color[1],
                base_color[2],
                multiply_alpha(coverage, base_color[3]),
            ]
        }
    };
    if color[3] == 0 {
        return None;
    }
    Some(color)
}

#[cfg(any(windows, test))]
fn multiply_alpha(left: u8, right: u8) -> u8 {
    let product = u16::from(left) * u16::from(right) + 127;
    u8::try_from(product / 255).unwrap_or(u8::MAX)
}

fn scaled_metric(value: f64, scale: f64, maximum: f64) -> Option<f32> {
    let scaled = value * scale;
    (scaled.is_finite() && scaled > 0.0 && scaled <= maximum).then_some(scaled as f32)
}

fn raster_extent(value: f64, scale: f64) -> Option<usize> {
    let extent = (value * scale).ceil();
    (extent.is_finite() && extent > 0.0 && extent <= MAX_LAYOUT_EXTENT).then_some(extent as usize)
}

fn checked_layout_raster_bytes(
    width: usize,
    height: usize,
    maximum_raster_bytes: u64,
) -> Option<usize> {
    let bytes = width.checked_mul(height)?.checked_mul(4)?;
    (u64::try_from(bytes).ok()? <= maximum_raster_bytes).then_some(bytes)
}

fn cluster_requires_glyph(cluster: &str) -> bool {
    cluster.chars().any(visible_character)
}

fn visible_character(character: char) -> bool {
    !character.is_whitespace()
        && !matches!(character, '\u{200c}' | '\u{200d}' | '\u{fe0e}' | '\u{fe0f}')
}

/// Installed families from the same font snapshot as shaping, hit testing and export.
/// The editor and settings both include the configurable generic names.
#[cfg(windows)]
#[must_use]
pub fn installed_font_families() -> Vec<String> {
    let mut names = vec![
        String::from("sans-serif"),
        String::from("serif"),
        String::from("monospace"),
    ];
    if let Ok(engine) = lock_text_engine(&RenderCancellation::new(&NEVER_CANCELLED)) {
        names.extend(
            engine
                .font_system
                .db()
                .faces()
                .filter_map(|face| face.families.first().map(|(family, _)| family.clone())),
        );
    }
    names.sort_by_cached_key(|s| s.to_lowercase());
    names.dedup();
    names
}

#[cfg(windows)]
fn system_font_directories() -> BTreeSet<PathBuf> {
    let mut directories = BTreeSet::new();
    if let Some(root) = env::var_os("SystemRoot") {
        directories.insert(PathBuf::from(root).join("Fonts"));
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        directories.insert(PathBuf::from(local).join("Microsoft/Windows/Fonts"));
    }
    directories
}

#[cfg(not(windows))]
fn system_font_directories() -> BTreeSet<PathBuf> {
    let mut directories = BTreeSet::new();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        directories.insert(PathBuf::from("/usr/share/fonts"));
        directories.insert(PathBuf::from("/usr/local/share/fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        directories.insert(PathBuf::from("/Library/Fonts"));
        directories.insert(PathBuf::from("/System/Library/Fonts"));
    }
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        directories.insert(home.join(".fonts"));
        directories.insert(home.join(".local/share/fonts"));
        #[cfg(target_os = "macos")]
        directories.insert(home.join("Library/Fonts"));
    }
    if let Some(data_home) = env::var_os("XDG_DATA_HOME") {
        directories.insert(PathBuf::from(data_home).join("fonts"));
    }
    if let Some(data_dirs) = env::var_os("XDG_DATA_DIRS") {
        directories.extend(env::split_paths(&data_dirs).map(|path| path.join("fonts")));
    }

    let mut configs = BTreeSet::from([PathBuf::from("/etc/fonts/fonts.conf")]);
    if let Some(config) = env::var_os("FONTCONFIG_FILE") {
        configs.insert(PathBuf::from(config));
    }
    if let Ok(entries) = fs::read_dir("/etc/fonts/conf.d") {
        configs.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
    }
    for config in configs {
        let Ok(contents) = fs::read_to_string(config) else {
            continue;
        };
        directories.extend(absolute_fontconfig_dirs(&contents));
    }
    directories.retain(|directory| directory.is_dir());
    directories
}

fn load_font_directories(database: &mut fontdb::Database, directories: BTreeSet<PathBuf>) {
    let mut pending = directories;
    let mut visited = BTreeSet::new();
    while let Some(path) = pending.pop_first() {
        let Ok(path) = fs::canonicalize(path) else {
            continue;
        };
        if !visited.insert(path.clone()) {
            continue;
        }
        if path.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                pending.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
            }
        } else if is_font_file(&path) {
            let _ = database.load_font_file(path);
        }
    }
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "ttf" | "ttc" | "otf" | "otc"
            )
        })
}

#[cfg(not(windows))]
fn absolute_fontconfig_dirs(contents: &str) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    let mut remaining = contents;
    while let Some(start) = remaining.find("<dir") {
        remaining = &remaining[start + "<dir".len()..];
        let Some(tag_end) = remaining.find('>') else {
            break;
        };
        remaining = &remaining[tag_end + 1..];
        let Some(value_end) = remaining.find("</dir>") else {
            break;
        };
        let value = remaining[..value_end].trim();
        let path = Path::new(value);
        if path.is_absolute() {
            directories.push(path.to_path_buf());
        }
        remaining = &remaining[value_end + "</dir>".len()..];
    }
    directories
}

fn set_generic_families(database: &mut fontdb::Database) {
    #[cfg(windows)]
    let preferences: [&[&str]; 3] = [
        &["Segoe UI", "Arial"],
        &["Times New Roman", "Georgia"],
        &["Consolas", "Courier New"],
    ];
    #[cfg(not(windows))]
    let preferences: [&[&str]; 3] = [
        &["DejaVu Sans", "Noto Sans", "Open Sans"],
        &["DejaVu Serif", "Noto Serif"],
        &["DejaVu Sans Mono", "Noto Sans Mono"],
    ];
    let [sans, serif, monospace] = preferences.map(|names| available_family(database, names));
    if let Some(family) = sans {
        database.set_sans_serif_family(family);
    }
    if let Some(family) = serif {
        database.set_serif_family(family);
    }
    if let Some(family) = monospace {
        database.set_monospace_family(family);
    }
}

fn available_family(database: &fontdb::Database, preferences: &[&str]) -> Option<String> {
    for preference in preferences {
        if let Some((family, _)) = database
            .faces()
            .flat_map(|face| &face.families)
            .find(|(family, _)| family.eq_ignore_ascii_case(preference))
        {
            return Some(family.clone());
        }
    }
    database
        .faces()
        .find_map(|face| face.families.first().map(|(family, _)| family.clone()))
}

fn system_locale() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.trim().is_empty()))
        .map_or_else(
            || "en-US".to_owned(),
            |locale| {
                locale
                    .split('.')
                    .next()
                    .unwrap_or("en-US")
                    .replace('_', "-")
            },
        )
}

fn rgba_bytes(color: Rgba) -> [u8; 4] {
    [
        normalized_channel(color.red),
        normalized_channel(color.green),
        normalized_channel(color.blue),
        normalized_channel(color.alpha),
    ]
}

fn normalized_channel(channel: f32) -> u8 {
    (f64::from(channel) * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Environment-independent bitmap fallback for fontless or unrenderable input.
#[derive(Debug)]
pub(crate) struct FallbackTextLayout {
    lines: Vec<Vec<char>>,
    start_x: f64,
    start_y: f64,
    font_size: f64,
    advance: f64,
    line_height: f64,
    available_width: f64,
    alignment: TextAlignment,
    bold: bool,
}

impl FallbackTextLayout {
    pub(crate) fn new(
        text: &str,
        bounds: Rect<Local>,
        font_size: f64,
        wrap_width: Option<f64>,
    ) -> Self {
        Self::new_cancellable(
            text,
            bounds,
            font_size,
            wrap_width,
            TextAlignment::Left,
            TextWeight::Normal,
            &RenderCancellation::new(&NEVER_CANCELLED),
        )
        .expect("the non-cancellable fallback renderer cannot be cancelled")
    }

    fn new_cancellable(
        text: &str,
        bounds: Rect<Local>,
        font_size: f64,
        wrap_width: Option<f64>,
        alignment: TextAlignment,
        weight: TextWeight,
        cancel: &RenderCancellation<'_>,
    ) -> Result<Self, RenderError> {
        cancel.checkpoint()?;
        let advance = font_size * 6.0 / 7.0;
        let maximum_columns = wrap_width.map_or(usize::MAX, |width| {
            (width / advance).floor().max(1.0) as usize
        });
        let mut lines = vec![Vec::new()];
        for (index, character) in text.chars().enumerate() {
            if index % 256 == 0 {
                cancel.checkpoint()?;
            }
            if character == '\n' {
                lines.push(Vec::new());
                continue;
            }
            if lines
                .last()
                .is_some_and(|line| line.len() >= maximum_columns)
            {
                lines.push(Vec::new());
            }
            lines
                .last_mut()
                .expect("a line always exists")
                .push(character);
        }
        Ok(Self {
            lines,
            start_x: bounds.min.x,
            start_y: bounds.min.y,
            font_size,
            advance,
            line_height: font_size * 9.0 / 7.0,
            available_width: wrap_width.unwrap_or(bounds.width()).min(bounds.width()),
            alignment,
            bold: matches!(
                weight,
                TextWeight::Semibold | TextWeight::Bold | TextWeight::Black
            ),
        })
    }

    pub(crate) fn centered(text: &str, bounds: Rect<Local>, font_size: f64) -> Self {
        let mut layout = Self::new(text, bounds, font_size, None);
        let width = text.chars().count() as f64 * layout.advance;
        layout.start_x = bounds.min.x + (bounds.width() - width) / 2.0;
        layout.start_y = bounds.min.y + (bounds.height() - font_size) / 2.0;
        layout
    }

    pub(crate) fn pixel_is_set(&self, point: Point<Local>) -> bool {
        let relative_y = point.y - self.start_y;
        if relative_y < 0.0 {
            return false;
        }
        let line_index = (relative_y / self.line_height).floor() as usize;
        let Some(line) = self.lines.get(line_index) else {
            return false;
        };
        let glyph_y = relative_y - line_index as f64 * self.line_height;
        if glyph_y < 0.0 || glyph_y >= self.font_size {
            return false;
        }
        let line_width = line.len() as f64 * self.advance;
        let alignment_offset = match self.alignment {
            TextAlignment::Left => 0.0,
            TextAlignment::Center => (self.available_width - line_width).max(0.0) / 2.0,
            TextAlignment::Right => (self.available_width - line_width).max(0.0),
        };
        let relative_x = point.x - self.start_x - alignment_offset;
        if relative_x < 0.0 {
            return false;
        }
        let column = (relative_x / self.advance).floor() as usize;
        let Some(character) = line.get(column).copied() else {
            return false;
        };
        let glyph_x = relative_x - column as f64 * self.advance;
        let glyph_width = self.font_size * 5.0 / 7.0;
        if glyph_x < 0.0 || glyph_x >= glyph_width {
            return false;
        }
        let bitmap_x = (glyph_x / glyph_width * 5.0).floor().clamp(0.0, 4.0) as u8;
        let bitmap_y = (glyph_y / self.font_size * 7.0).floor().clamp(0.0, 6.0) as usize;
        let row = glyph_rows(character)[bitmap_y];
        let bit = 1 << (4 - bitmap_x);
        row & bit != 0 || (self.bold && bitmap_x > 0 && row & (bit << 1) != 0)
    }
}

fn glyph_rows(character: char) -> [u8; 7] {
    match character.to_ascii_uppercase() {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1e, 0x01, 0x01, 0x0e, 0x01, 0x01, 0x1e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x10, 0x1e, 0x01, 0x01, 0x1e],
        '6' => [0x0e, 0x10, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x01, 0x0e],
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0f, 0x10, 0x10, 0x10, 0x10, 0x10, 0x0f],
        'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0f, 0x10, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'J' => [0x01, 0x01, 0x01, 0x01, 0x11, 0x11, 0x0e],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0a],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1f],
        ' ' => [0; 7],
        '-' => [0, 0, 0, 0x1f, 0, 0, 0],
        '.' => [0, 0, 0, 0, 0, 0x0c, 0x0c],
        ':' => [0, 0x0c, 0x0c, 0, 0x0c, 0x0c, 0],
        _ => {
            let code = u32::from(character);
            [
                0x1f,
                0x11,
                0x10 | (code as u8 & 0x0f),
                0x10 | ((code >> 4) as u8 & 0x0f),
                0x10 | ((code >> 8) as u8 & 0x0f),
                0x11,
                0x1f,
            ]
        }
    }
}

fn cursor_vertical_offset(text: &TextObject, bounds: Rect<Local>, buffer: &Buffer) -> f64 {
    let height = buffer
        .layout_runs()
        .map(|run| f64::from(run.line_top + run.line_height))
        .fold(0., f64::max);
    text.vertical_alignment.offset(bounds.height(), height)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        sync::atomic::{AtomicBool, Ordering},
    };

    use cookie_cutter_core::{Local, Point, Rect, TextAlignment, TextWeight, scene::Rgba};
    use unicode_segmentation::UnicodeSegmentation;

    use super::{
        CosmicTextLayout, NEVER_CANCELLED, RenderCancellation, RenderError, TextBackend,
        TextCaretAffinity, TextCaretGeometry, TextCaretPosition, TextEngine, TextLayout,
        TextObject, checked_layout_raster_bytes, checked_swash_working_set, cosmic_weight,
        hit_test_text_cancellable, hit_test_text_with_engine, measure_text_cancellable,
        measure_text_with_engine, text_caret_geometry_cancellable, text_caret_geometry_with_engine,
    };

    const TEST_RASTER_BYTES: u64 = 4 * 1_024 * 1_024;

    fn bounds(width: f64, height: f64) -> Rect<Local> {
        Rect::from_xywh(10.0, 20.0, width, height).unwrap()
    }

    fn text(value: &str, family: &str, wrap_width: Option<f64>) -> TextObject {
        TextObject {
            vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
            box_height: None,
            text: value.to_owned(),
            font_family: family.to_owned(),
            resolved_faces: Vec::new(),
            font_size: 24.0,
            wrap_width,
            alignment: TextAlignment::Left,
            weight: TextWeight::Normal,
            color: Rgba::WHITE,
        }
    }

    fn cosmic(layout: &TextLayout) -> Option<&CosmicTextLayout> {
        if let TextBackend::Cosmic(cosmic) = &layout.backend {
            Some(cosmic)
        } else {
            None
        }
    }

    fn caret_point(geometry: TextCaretGeometry) -> Point<Local> {
        Point::new(
            geometry.caret_rect.min.x,
            (geometry.line_rect.min.y + geometry.line_rect.max.y) * 0.5,
        )
    }

    #[test]
    fn production_text_raster_uses_the_platform_backend_with_rgba_channels() {
        let mut object = text("GTK", "DejaVu Sans", None);
        object.color = Rgba {
            red: 1.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        };
        let layout = TextLayout::new(&object, bounds(160.0, 60.0), 1.0, TEST_RASTER_BYTES);
        #[cfg(not(windows))]
        assert!(matches!(layout.backend, TextBackend::Pango(_)));
        #[cfg(windows)]
        assert!(matches!(layout.backend, TextBackend::Cosmic(_)));
        let painted = (20..80).find_map(|y| {
            (10..170).find_map(|x| layout.pixel(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5)))
        });
        let painted = painted.expect("the production renderer must rasterize visible text");
        assert!(painted[0] > painted[1]);
        assert!(painted[0] > painted[2]);
        assert!(painted[3] > 0);
    }

    #[test]
    fn swash_raster_and_caret_move_together_for_vertical_alignment() {
        use cookie_cutter_core::config::VerticalAlignment;

        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let area = bounds(160., 120.);
        let mut object = text("Ag", "sans-serif", None);
        let mut measure = |alignment| {
            object.vertical_alignment = alignment;
            let layout =
                TextLayout::new_with_engine(&object, area, 1., TEST_RASTER_BYTES, &mut engine);
            let raster = cosmic(&layout).expect("expected a shaped text raster");
            let first_row = raster
                .pixels
                .chunks_exact(raster.width * 4)
                .position(|row| row.chunks_exact(4).any(|pixel| pixel[3] != 0))
                .expect("at least one visible glyph");
            let caret = text_caret_geometry_with_engine(
                &object,
                area,
                TextCaretPosition::new(0, TextCaretAffinity::After),
                64,
                &mut engine,
                &RenderCancellation::new(&NEVER_CANCELLED),
            )
            .unwrap()
            .unwrap();
            (first_row as f64, caret.caret_rect.min.y)
        };
        let top = measure(VerticalAlignment::Top);
        let middle = measure(VerticalAlignment::Middle);
        let bottom = measure(VerticalAlignment::Bottom);
        assert!(top.0 < middle.0 && middle.0 < bottom.0);
        for (pixel, caret) in [middle, bottom] {
            assert!(((pixel - top.0) - (caret - top.1)).abs() <= 1.0);
        }
    }

    #[test]
    fn text_raster_honors_multiline_alignment_and_weight() {
        let raster_bounds = bounds(180.0, 90.0);
        let mut left = text("Cookie Cutter\ntext", "DejaVu Sans", Some(180.0));
        left.alignment = TextAlignment::Left;
        let left_layout = TextLayout::new(&left, raster_bounds, 1.0, TEST_RASTER_BYTES);
        let mut right = left.clone();
        right.alignment = TextAlignment::Right;
        let right_layout = TextLayout::new(&right, raster_bounds, 1.0, TEST_RASTER_BYTES);
        let first_painted_x = |layout: &TextLayout| {
            (10..190).find(|x| {
                (20..110).any(|y| {
                    layout
                        .pixel(Point::new(f64::from(*x) + 0.5, f64::from(y) + 0.5))
                        .is_some()
                })
            })
        };
        assert!(first_painted_x(&right_layout) > first_painted_x(&left_layout));
        assert!((20..48).any(|y| {
            (10..190).any(|x| {
                left_layout
                    .pixel(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5))
                    .is_some()
            })
        }));
        assert!((48..90).any(|y| {
            (10..190).any(|x| {
                left_layout
                    .pixel(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5))
                    .is_some()
            })
        }));

        #[cfg(not(windows))]
        {
            use super::pango_weight;
            assert_eq!(pango_weight(TextWeight::Light), pango::Weight::Light);
            assert_eq!(pango_weight(TextWeight::Normal), pango::Weight::Normal);
            assert_eq!(pango_weight(TextWeight::Medium), pango::Weight::Medium);
            assert_eq!(pango_weight(TextWeight::Semibold), pango::Weight::Semibold);
            assert_eq!(pango_weight(TextWeight::Bold), pango::Weight::Bold);
            assert_eq!(pango_weight(TextWeight::Black), pango::Weight::Heavy);
        }
        assert_eq!(cosmic_weight(TextWeight::Light), cosmic_text::Weight::LIGHT);
        assert_eq!(
            cosmic_weight(TextWeight::Normal),
            cosmic_text::Weight::NORMAL
        );
        assert_eq!(
            cosmic_weight(TextWeight::Medium),
            cosmic_text::Weight::MEDIUM
        );
        assert_eq!(
            cosmic_weight(TextWeight::Semibold),
            cosmic_text::Weight::SEMIBOLD
        );
        assert_eq!(cosmic_weight(TextWeight::Bold), cosmic_text::Weight::BOLD);
        assert_eq!(cosmic_weight(TextWeight::Black), cosmic_text::Weight::BLACK);

        // Installed font sets are allowed to resolve normal and bold requests to
        // the same physical face. Exercise the visual weight distinction through
        // the deterministic built-in fallback instead of depending on host fonts.
        let mut fontless = TextEngine::fontless();
        let normal_fallback = TextLayout::new_with_engine(
            &left,
            raster_bounds,
            1.0,
            TEST_RASTER_BYTES,
            &mut fontless,
        );
        let mut bold = left.clone();
        bold.weight = TextWeight::Bold;
        let bold_fallback = TextLayout::new_with_engine(
            &bold,
            raster_bounds,
            1.0,
            TEST_RASTER_BYTES,
            &mut fontless,
        );
        assert!(matches!(
            normal_fallback.backend,
            TextBackend::Fallback { .. }
        ));
        assert!(matches!(
            bold_fallback.backend,
            TextBackend::Fallback { .. }
        ));
        let signature = |layout: &TextLayout| {
            (20..110)
                .flat_map(|y| (10..190).map(move |x| (x, y)))
                .filter_map(|(x, y)| {
                    layout.pixel(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5))
                })
                .fold(0_u64, |sum, pixel| sum + u64::from(pixel[3]))
        };
        assert!(signature(&bold_fallback) > signature(&normal_fallback));
    }

    #[test]
    fn advanced_shaping_marks_rtl_runs_and_reorders_clusters() {
        let value = "שלום";
        let layout = TextLayout::new(
            &text(value, "DejaVu Sans", None),
            bounds(180.0, 50.0),
            1.0,
            TEST_RASTER_BYTES,
        );
        let Some(cosmic) = cosmic(&layout) else {
            return;
        };
        let run = cosmic.runs.iter().find(|run| run.rtl).expect("RTL run");
        assert!(run.glyphs.iter().all(|glyph| glyph.glyph_id != 0));
        assert!(
            run.glyphs
                .windows(2)
                .any(|pair| pair[0].start > pair[1].start || pair[0].x > pair[1].x),
            "RTL clusters must not retain a naive left-to-right character order"
        );
    }

    #[test]
    fn combining_sequence_is_one_shaping_cluster() {
        let value = "e\u{301}";
        let layout = TextLayout::new(
            &text(value, "DejaVu Sans", None),
            bounds(120.0, 50.0),
            1.0,
            TEST_RASTER_BYTES,
        );
        let Some(cosmic) = cosmic(&layout) else {
            return;
        };
        let clusters = cosmic
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| (glyph.start, glyph.end))
            .collect::<BTreeSet<_>>();
        assert_eq!(clusters, BTreeSet::from([(0, value.len())]));
    }

    #[test]
    fn fixed_width_text_wraps_into_multiple_layout_runs() {
        let layout = TextLayout::new(
            &text("wrap these words across lines", "DejaVu Sans", Some(70.0)),
            bounds(180.0, 180.0),
            1.0,
            TEST_RASTER_BYTES,
        );
        let Some(cosmic) = cosmic(&layout) else {
            return;
        };
        assert!(cosmic.runs.len() >= 2);
        assert!(cosmic.runs.iter().all(|run| !run.glyphs.is_empty()));
    }

    #[test]
    fn missing_requested_family_uses_font_fallback_and_fontless_mode_stays_visible() {
        let object = text("Fallback", "Definitely Missing Cookie Cutter Font", None);
        let layout = TextLayout::new(&object, bounds(180.0, 50.0), 1.0, TEST_RASTER_BYTES);
        if let Some(cosmic) = cosmic(&layout) {
            assert!(!cosmic.resolved_faces.is_empty());
            assert!(
                cosmic
                    .resolved_faces
                    .iter()
                    .all(|face| !face.contains("Definitely Missing"))
            );
        }

        let mut fontless = TextEngine::fontless();
        let fallback = TextLayout::new_with_engine(
            &object,
            bounds(180.0, 50.0),
            1.0,
            TEST_RASTER_BYTES,
            &mut fontless,
        );
        assert!(matches!(fallback.backend, TextBackend::Fallback { .. }));
        assert!((20..44).any(|y| {
            (10..100).any(|x| {
                fallback
                    .pixel(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5))
                    .is_some()
            })
        }));
    }

    #[test]
    fn emoji_cluster_is_shaped_and_rasterized() {
        let value = "A🙂";
        let layout = TextLayout::new(
            &text(value, "DejaVu Sans", None),
            bounds(120.0, 50.0),
            1.0,
            TEST_RASTER_BYTES,
        );
        let Some(cosmic) = cosmic(&layout) else {
            return;
        };
        assert!(
            cosmic
                .runs
                .iter()
                .flat_map(|run| &run.glyphs)
                .any(|glyph| glyph.start == "A".len()
                    && glyph.end == value.len()
                    && glyph.glyph_id != 0)
        );
        assert!(!cosmic.pixels.is_empty());
    }

    #[test]
    fn shaped_pixels_are_clipped_to_the_local_text_box() {
        let object = text("MMMM", "DejaVu Sans", None);
        let local_bounds = bounds(12.0, 10.0);
        let layout = TextLayout::new(&object, local_bounds, 2.0, TEST_RASTER_BYTES);
        let Some(cosmic) = cosmic(&layout) else {
            return;
        };
        assert_eq!((cosmic.width, cosmic.height), (24, 20));
        assert_eq!(cosmic.pixels.len(), 24 * 20 * 4);
        assert!(layout.pixel(Point::new(9.99, 25.0)).is_none());
        assert!(layout.pixel(Point::new(22.01, 25.0)).is_none());
        assert!(layout.pixel(Point::new(15.0, 30.01)).is_none());
    }

    #[test]
    fn dense_raster_length_is_checked_before_allocation() {
        assert_eq!(checked_layout_raster_bytes(24, 20, 1_920), Some(1_920));
        assert_eq!(checked_layout_raster_bytes(24, 20, 1_919), None);
        assert_eq!(checked_layout_raster_bytes(usize::MAX, 2, u64::MAX), None);
    }

    #[test]
    fn insufficient_raster_allowance_uses_raster_free_fallback() {
        let object = text("bounded", "DejaVu Sans", None);
        let layout = TextLayout::new(&object, bounds(180.0, 50.0), 1.0, 1);
        assert!(matches!(layout.backend, TextBackend::Fallback { .. }));
    }

    #[test]
    fn glyph_working_set_is_rejected_before_swash_rasterizes() {
        let exact = 2 * 2 * super::SWASH_RASTER_BYTES_PER_PIXEL
            + 3 * super::SWASH_OUTLINE_BYTES_PER_COMMAND
            + super::SWASH_FIXED_WORKING_BYTES;
        assert!(checked_swash_working_set(2, 2, 3, exact));
        assert!(!checked_swash_working_set(2, 2, 3, exact - 1));

        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let mut object = text("M", "DejaVu Sans", None);
        object.font_size = 1_024.0;
        let layout = TextLayout::new_with_engine(&object, bounds(1.0, 1.0), 1.0, 4, &mut engine);
        assert!(matches!(layout.backend, TextBackend::Fallback { .. }));
        assert_eq!(engine.swash_raster_calls, 0);
    }

    #[test]
    fn bounded_measurement_uses_shaped_advances_without_rasterizing() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let narrow = measure_text_with_engine(
            &text("iiiiiiii", "DejaVu Sans", None),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("system shaping");
        let wide = measure_text_with_engine(
            &text("WWWWWWWW", "DejaVu Sans", None),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("system shaping");

        assert!(wide.width > narrow.width * 2.0);
        assert!(!wide.resolved_faces.is_empty());
        assert_eq!(engine.swash_raster_calls, 0);
    }

    #[test]
    fn bounded_measurement_reflows_fixed_width_and_preserves_exact_width() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let value = "wrap these shaped words across several lines";
        let narrow = measure_text_with_engine(
            &text(value, "DejaVu Sans", Some(70.0)),
            128,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("system shaping");
        let wide = measure_text_with_engine(
            &text(value, "DejaVu Sans", Some(300.0)),
            128,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("system shaping");

        assert!((narrow.width - 70.0).abs() < f64::EPSILON);
        assert!((wide.width - 300.0).abs() < f64::EPSILON);
        assert!(narrow.height > wide.height);
    }

    #[test]
    fn persisted_fallback_faces_do_not_change_auto_width_measurement() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let mut object = text("漢iiiiiiii", "Fira Code", None);
        let Some(committed) = measure_text_with_engine(&object, 128, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        object.resolved_faces = committed.resolved_faces.clone();
        let export = measure_text_with_engine(&object, 128, &mut engine, &cancel)
            .unwrap()
            .expect("the immutable font snapshot must repeat a successful measurement");

        assert_eq!(export, committed);
    }

    #[test]
    fn persisted_fallback_faces_keep_fixed_wrap_within_committed_height() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let mut object = text("漢 iiiiiiii WWWWWWWW 漢 iiiiiiii", "Fira Code", Some(120.0));
        let Some(committed) = measure_text_with_engine(&object, 256, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let committed_bounds = bounds(committed.width, committed.height);
        let preview = TextLayout::new_with_engine(
            &object,
            committed_bounds,
            1.0,
            TEST_RASTER_BYTES,
            &mut engine,
        );
        object.resolved_faces = committed.resolved_faces.clone();
        let export = measure_text_with_engine(&object, 256, &mut engine, &cancel)
            .unwrap()
            .expect("the immutable font snapshot must repeat a successful measurement");
        let exported = TextLayout::new_with_engine(
            &object,
            committed_bounds,
            1.0,
            TEST_RASTER_BYTES,
            &mut engine,
        );

        assert_eq!(export.width.to_bits(), committed.width.to_bits());
        assert_eq!(export.height.to_bits(), committed.height.to_bits());
        assert_eq!(export.resolved_faces, committed.resolved_faces);
        for y in 0..committed.height.ceil() as u32 {
            for x in 0..committed.width.ceil() as u32 {
                let point = Point::new(
                    committed_bounds.min.x + f64::from(x) + 0.5,
                    committed_bounds.min.y + f64::from(y) + 0.5,
                );
                assert_eq!(exported.pixel(point), preview.pixel(point));
            }
        }
    }

    #[test]
    fn combining_cluster_clamps_and_pointer_hit_round_trips() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let object = text("e\u{301}x", "DejaVu Sans", None);
        let Some(measurement) =
            measure_text_with_engine(&object, 64, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let local_bounds = bounds(measurement.width, measurement.height);
        let Some(clamped) = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            TextCaretPosition::new(1, TextCaretAffinity::After),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap() else {
            return;
        };
        assert_eq!(clamped.position.byte_offset, 0);

        let position = TextCaretPosition::new("e\u{301}".len(), TextCaretAffinity::Before);
        let geometry = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            position,
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("a shaped combining cluster has caret geometry");
        let hit = hit_test_text_with_engine(
            &object,
            local_bounds,
            caret_point(geometry),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("a shaped caret point must hit");
        assert_eq!(hit.position.byte_offset, position.byte_offset);
    }

    #[test]
    fn emoji_fallback_cluster_is_one_caret_step_and_round_trips() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let object = text("a😀b", "Fira Code", None);
        let Some(measurement) =
            measure_text_with_engine(&object, 64, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let local_bounds = bounds(measurement.width, measurement.height);
        let Some(clamped) = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            TextCaretPosition::new(2, TextCaretAffinity::After),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap() else {
            return;
        };
        assert_eq!(clamped.position.byte_offset, 1);

        let after_emoji = TextCaretPosition::new(5, TextCaretAffinity::Before);
        let geometry = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            after_emoji,
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("fallback emoji caret");
        let hit = hit_test_text_with_engine(
            &object,
            local_bounds,
            caret_point(geometry),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("fallback emoji caret point must hit");
        assert_eq!(hit.position.byte_offset, after_emoji.byte_offset);
    }

    #[test]
    fn rtl_carets_follow_visual_order_and_pointer_hits_round_trip() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let object = text("שלום", "DejaVu Sans", None);
        let Some(measurement) =
            measure_text_with_engine(&object, 64, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let local_bounds = bounds(measurement.width, measurement.height);
        let start = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            TextCaretPosition::new(0, TextCaretAffinity::After),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("RTL start caret");
        let end = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            TextCaretPosition::new(object.text.len(), TextCaretAffinity::Before),
            64,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("RTL end caret");
        assert!(start.caret_rect.min.x > end.caret_rect.min.x);

        for geometry in [start, end] {
            let hit = hit_test_text_with_engine(
                &object,
                local_bounds,
                caret_point(geometry),
                64,
                &mut engine,
                &cancel,
            )
            .unwrap()
            .expect("RTL caret point must hit");
            assert_eq!(hit.position.byte_offset, geometry.position.byte_offset);
        }
    }

    #[test]
    fn wrapped_line_geometry_and_pointer_hit_round_trip() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let object = text(
            "wrap these shaped words across several visual lines",
            "DejaVu Sans",
            Some(90.0),
        );
        let Some(measurement) =
            measure_text_with_engine(&object, 128, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let local_bounds = bounds(measurement.width, measurement.height);
        let first = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            TextCaretPosition::new(0, TextCaretAffinity::After),
            128,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("first wrapped caret");
        let mut later = None;
        for (offset, _) in object.text.grapheme_indices(true).skip(1) {
            let geometry = text_caret_geometry_with_engine(
                &object,
                local_bounds,
                TextCaretPosition::new(offset, TextCaretAffinity::After),
                128,
                &mut engine,
                &cancel,
            )
            .unwrap();
            if geometry.is_some_and(|geometry| geometry.line_rect.min.y > first.line_rect.min.y) {
                later = geometry;
                break;
            }
        }
        let later = later.expect("fixed-width text must expose a later visual line");
        let hit = hit_test_text_with_engine(
            &object,
            local_bounds,
            caret_point(later),
            128,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("wrapped caret point must hit");
        assert_eq!(hit.position.byte_offset, later.position.byte_offset);
        assert_eq!(hit.line_rect, later.line_rect);
    }

    #[test]
    fn caret_layout_keeps_requested_family_after_faces_are_persisted() {
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut engine = TextEngine::system();
        if engine.font_system.db().is_empty() {
            return;
        }
        let mut object = text("漢iiiiiiii", "Fira Code", None);
        let Some(measurement) =
            measure_text_with_engine(&object, 128, &mut engine, &cancel).unwrap()
        else {
            return;
        };
        let local_bounds = bounds(measurement.width, measurement.height);
        let position = TextCaretPosition::new(object.text.len(), TextCaretAffinity::Before);
        let Some(before) = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            position,
            128,
            &mut engine,
            &cancel,
        )
        .unwrap() else {
            return;
        };
        object.resolved_faces = measurement.resolved_faces;
        let after = text_caret_geometry_with_engine(
            &object,
            local_bounds,
            position,
            128,
            &mut engine,
            &cancel,
        )
        .unwrap()
        .expect("persisted identities must retain the requested-family layout");
        assert_eq!(after, before);
    }

    #[test]
    fn cursor_apis_are_bounded_cancellable_and_fontless_safe() {
        let object = text("cursor", "DejaVu Sans", None);
        let local_bounds = bounds(120.0, 50.0);
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            hit_test_text_cancellable(
                &object,
                local_bounds,
                Point::new(20.0, 30.0),
                64,
                &cancelled,
            ),
            Err(RenderError::Cancelled)
        ));
        assert!(matches!(
            text_caret_geometry_cancellable(
                &object,
                local_bounds,
                TextCaretPosition::default(),
                64,
                &cancelled,
            ),
            Err(RenderError::Cancelled)
        ));

        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        let mut fontless = TextEngine::fontless();
        assert!(
            hit_test_text_with_engine(
                &object,
                local_bounds,
                Point::new(20.0, 30.0),
                64,
                &mut fontless,
                &cancel,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            text_caret_geometry_with_engine(
                &object,
                local_bounds,
                TextCaretPosition::default(),
                64,
                &mut fontless,
                &cancel,
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn measurement_is_bounded_and_cancellable() {
        let cancel = AtomicBool::new(true);
        let error = measure_text_cancellable(&text("cancelled", "DejaVu Sans", None), 64, &cancel)
            .unwrap_err();
        assert!(matches!(error, RenderError::Cancelled));

        cancel.store(false, Ordering::Release);
        assert!(
            measure_text_cancellable(&text("too long", "DejaVu Sans", None), 1, &cancel,)
                .unwrap()
                .is_none()
        );

        let mut fontless = TextEngine::fontless();
        assert!(
            measure_text_with_engine(
                &text("fallback", "sans-serif", None),
                64,
                &mut fontless,
                &RenderCancellation::new(&NEVER_CANCELLED),
            )
            .unwrap()
            .is_none()
        );
    }
}
