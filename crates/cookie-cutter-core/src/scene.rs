use std::{
    collections::VecDeque,
    fmt,
    mem::{self, size_of},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Affine, CoreError, GlobalLogical, Local, Point, Rect,
    config::{
        Config, DefaultTool, DisabledTool, MAXIMUM_RETAINED_SCENE_MEMORY_BYTES, TextAlignment,
        TextWeight,
    },
};

macro_rules! stable_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            #[must_use]
            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }

            #[must_use]
            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

stable_id!(RegionId);
stable_id!(ObjectId);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRegion {
    pub id: RegionId,
    pub rect: Rect<GlobalLogical>,
}

impl CaptureRegion {
    pub fn new(rect: Rect<GlobalLogical>) -> Result<Self, CoreError> {
        if rect.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "capture region must be non-empty",
            ));
        }
        Ok(Self {
            id: RegionId::new(),
            rect,
        })
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        self.rect.min.validate()?;
        self.rect.max.validate()?;
        if self.rect.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "capture region must be non-empty",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ToolKind {
    #[default]
    Region,
    Pointer,
    Pencil,
    Brush,
    Rectangle,
    Ellipse,
    Arrow,
    Step,
    Text,
    Highlight,
    BlurHighlight,
    Blur,
    SmartCensor,
    Pixelate,
    StrongBlur,
    StrongPixelate,
    Eraser,
}

impl ToolKind {
    #[must_use]
    pub const fn creates_scene_object(self) -> bool {
        !matches!(self, Self::Region | Self::Pointer)
    }
}

impl From<DefaultTool> for ToolKind {
    fn from(tool: DefaultTool) -> Self {
        match tool {
            DefaultTool::Region => Self::Region,
            // The editor owns QR scanning; the retained scene stays neutral.
            DefaultTool::Pointer | DefaultTool::Qr => Self::Pointer,
            DefaultTool::Pencil => Self::Pencil,
            DefaultTool::Brush => Self::Brush,
            DefaultTool::Rectangle => Self::Rectangle,
            DefaultTool::Ellipse => Self::Ellipse,
            DefaultTool::Arrow => Self::Arrow,
            DefaultTool::Step => Self::Step,
            DefaultTool::Text => Self::Text,
            DefaultTool::Highlight => Self::Highlight,
            DefaultTool::BlurHighlight => Self::BlurHighlight,
            DefaultTool::Blur => Self::Blur,
            DefaultTool::SmartCensor => Self::SmartCensor,
            DefaultTool::Pixelate => Self::Pixelate,
            DefaultTool::StrongBlur => Self::StrongBlur,
            DefaultTool::StrongPixelate => Self::StrongPixelate,
            DefaultTool::Eraser => Self::Eraser,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SceneObjectKind {
    Pencil,
    Brush,
    Rectangle,
    Ellipse,
    Arrow,
    Step,
    Text,
    Highlight,
    BlurHighlight,
    Blur,
    SmartCensor,
    Pixelate,
    StrongBlur,
    StrongPixelate,
    Eraser,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rgba {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

impl Rgba {
    pub const RED: Self = Self {
        red: 1.0,
        green: 0.23,
        blue: 0.19,
        alpha: 1.0,
    };
    pub const WHITE: Self = Self {
        red: 1.0,
        green: 1.0,
        blue: 1.0,
        alpha: 1.0,
    };

    pub fn validate(self) -> Result<Self, CoreError> {
        if [self.red, self.green, self.blue, self.alpha]
            .into_iter()
            .all(|channel| channel.is_finite() && (0.0..=1.0).contains(&channel))
        {
            Ok(self)
        } else {
            Err(CoreError::InvalidGeometry(
                "color channels must be finite and between zero and one",
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrokeSample {
    pub position: Point<Local>,
    pub pressure: f32,
    pub opacity: f32,
}

impl StrokeSample {
    fn validate(self) -> Result<(), CoreError> {
        self.position.validate()?;
        if !self.pressure.is_finite()
            || !(0.0..=1.0).contains(&self.pressure)
            || !self.opacity.is_finite()
            || !(0.0..=1.0).contains(&self.opacity)
        {
            return Err(CoreError::InvalidGeometry(
                "stroke sample pressure and opacity must be normalized",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CapStyle {
    Square,
    #[default]
    Round,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PencilObject {
    pub samples: Vec<StrokeSample>,
    pub width: f64,
    pub color: Rgba,
    pub smoothing: f64,
    pub cap: CapStyle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrushObject {
    pub samples: Vec<StrokeSample>,
    pub size: f64,
    pub hardness: f64,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShapeStyle {
    pub shape: crate::config::ShapeKind,
    pub sides: f64,
    pub stroke_color: Rgba,
    pub stroke_width: f64,
    pub fill_color: Rgba,
    pub corner_radius: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArrowObject {
    pub end_color: Option<Rgba>,
    pub end_head_size: Option<f64>,
    pub end_stroke_width: f64,
    pub start_head: crate::config::ArrowHead,
    pub end_head: crate::config::ArrowHead,
    pub start: Point<Local>,
    pub end: Point<Local>,
    pub stroke_color: Rgba,
    pub stroke_width: f64,
    pub head_size: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepObject {
    /// Numbering sequence that owns this marker (0 is the default profile).
    pub profile: u8,
    pub label: i64,
    pub fill_color: Rgba,
    pub text_color: Rgba,
    /// Local pointer tip, absent until the start handle has been dragged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<Point<Local>>,
}

impl StepObject {
    /// The handle starts at the circle's center without activating its pointer.
    pub fn start_handle_point(&self, circle: Rect<Local>) -> Point<Local> {
        self.start.unwrap_or_else(|| {
            Point::new(
                circle.min.x.midpoint(circle.max.x),
                circle.min.y.midpoint(circle.max.y),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextObject {
    pub vertical_alignment: crate::config::VerticalAlignment,
    pub box_height: Option<f64>,
    pub text: String,
    pub font_family: String,
    pub resolved_faces: Vec<String>,
    pub font_size: f64,
    pub wrap_width: Option<f64>,
    pub alignment: TextAlignment,
    pub weight: TextWeight,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SceneObjectPayload {
    Pencil(PencilObject),
    Brush(BrushObject),
    Rectangle(ShapeStyle),
    Ellipse(ShapeStyle),
    Arrow(ArrowObject),
    Step(StepObject),
    Text(TextObject),
    Highlight {
        opacity: f64,
        corner_radius: f64,
    },
    BlurHighlight {
        radius: f64,
        corner_radius: f64,
    },
    Blur {
        radius: f64,
    },
    SmartCensor,
    Pixelate {
        block_size: f64,
        phase_x: f64,
        phase_y: f64,
    },
    StrongBlur {
        radius: f64,
        seed: u64,
    },
    StrongPixelate {
        block_size: f64,
        seed: u64,
    },
    Eraser {
        samples: Vec<StrokeSample>,
        width: f64,
        hardness: f64,
    },
}

impl SceneObjectPayload {
    #[must_use]
    pub const fn kind(&self) -> SceneObjectKind {
        match self {
            Self::Pencil(_) => SceneObjectKind::Pencil,
            Self::Brush(_) => SceneObjectKind::Brush,
            Self::Rectangle(_) => SceneObjectKind::Rectangle,
            Self::Ellipse(_) => SceneObjectKind::Ellipse,
            Self::Arrow(_) => SceneObjectKind::Arrow,
            Self::Step(_) => SceneObjectKind::Step,
            Self::Text(_) => SceneObjectKind::Text,
            Self::Highlight { .. } => SceneObjectKind::Highlight,
            Self::BlurHighlight { .. } => SceneObjectKind::BlurHighlight,
            Self::Blur { .. } => SceneObjectKind::Blur,
            Self::SmartCensor => SceneObjectKind::SmartCensor,
            Self::Pixelate { .. } => SceneObjectKind::Pixelate,
            Self::StrongBlur { .. } => SceneObjectKind::StrongBlur,
            Self::StrongPixelate { .. } => SceneObjectKind::StrongPixelate,
            Self::Eraser { .. } => SceneObjectKind::Eraser,
        }
    }

    fn validate(&self, maximum_text_bytes: usize) -> Result<(), CoreError> {
        match self {
            Self::Pencil(stroke) => {
                validate_samples(&stroke.samples)?;
                positive_finite(stroke.width, "pencil width")?;
                normalized(stroke.smoothing, "pencil smoothing")?;
                stroke.color.validate()?;
            }
            Self::Brush(stroke) => {
                validate_samples(&stroke.samples)?;
                positive_finite(stroke.size, "brush size")?;
                normalized(stroke.hardness, "brush hardness")?;
                stroke.color.validate()?;
            }
            Self::Rectangle(style) | Self::Ellipse(style) => validate_shape_style(style)?,
            Self::Arrow(arrow) => {
                arrow.start.validate()?;
                arrow.end.validate()?;
                nonnegative_finite(arrow.stroke_width, "arrow stroke width")?;
                nonnegative_finite(arrow.end_stroke_width, "arrow end stroke width")?;
                positive_finite(arrow.head_size, "arrow head size")?;
                if let Some(size) = arrow.end_head_size {
                    positive_finite(size, "arrow end head size")?;
                }
                if let Some(color) = arrow.end_color {
                    color.validate()?;
                }
                arrow.stroke_color.validate()?;
            }
            Self::Step(step) => {
                if step.profile > 9 {
                    return Err(CoreError::InvalidCommand(
                        "step profile must be 0 through 9",
                    ));
                }
                step.fill_color.validate()?;
                step.text_color.validate()?;
                if let Some(start) = step.start {
                    start.validate()?;
                }
            }
            Self::Text(text) => {
                if text.text.len() > maximum_text_bytes {
                    return Err(CoreError::ResourceLimit {
                        resource: "text_bytes",
                        required: u64::try_from(text.text.len()).unwrap_or(u64::MAX),
                        limit: u64::try_from(maximum_text_bytes).unwrap_or(u64::MAX),
                    });
                }
                if text.font_family.trim().is_empty() {
                    return Err(CoreError::InvalidGeometry(
                        "text font family must not be empty",
                    ));
                }
                positive_finite(text.font_size, "text font size")?;
                if let Some(height) = text.box_height {
                    positive_finite(height, "text box height")?;
                }
                if let Some(width) = text.wrap_width {
                    positive_finite(width, "text wrap width")?;
                }
                text.color.validate()?;
            }
            Self::Highlight {
                opacity,
                corner_radius,
            } => {
                normalized(*opacity, "highlight opacity")?;
                nonnegative_finite(*corner_radius, "highlight corner radius")?;
            }
            Self::BlurHighlight {
                radius,
                corner_radius,
            } => {
                positive_finite(*radius, "highlight blur radius")?;
                nonnegative_finite(*corner_radius, "highlight corner radius")?;
            }
            Self::Blur { radius } => positive_finite(*radius, "blur radius")?,
            Self::SmartCensor => {}
            Self::Pixelate {
                block_size,
                phase_x,
                phase_y,
            } => {
                positive_finite(*block_size, "pixelate block size")?;
                finite(*phase_x, "pixelate phase")?;
                finite(*phase_y, "pixelate phase")?;
            }
            Self::StrongBlur { radius, .. } => {
                positive_finite(*radius, "strong blur radius")?;
            }
            Self::StrongPixelate { block_size, .. } => {
                positive_finite(*block_size, "strong pixelate block size")?;
            }
            Self::Eraser {
                samples,
                width,
                hardness,
            } => {
                validate_samples(samples)?;
                positive_finite(*width, "eraser width")?;
                normalized(*hardness, "eraser hardness")?;
            }
        }
        Ok(())
    }

    fn retained_heap_bytes(&self) -> Result<u64, CoreError> {
        match self {
            Self::Pencil(stroke) => allocation_bytes::<StrokeSample>(stroke.samples.capacity()),
            Self::Brush(stroke) => allocation_bytes::<StrokeSample>(stroke.samples.capacity()),
            Self::Text(text) => {
                let mut bytes = allocation_bytes::<u8>(text.text.capacity())?;
                checked_add_memory(
                    &mut bytes,
                    allocation_bytes::<u8>(text.font_family.capacity())?,
                )?;
                checked_add_memory(
                    &mut bytes,
                    allocation_bytes::<String>(text.resolved_faces.capacity())?,
                )?;
                for face in &text.resolved_faces {
                    checked_add_memory(&mut bytes, allocation_bytes::<u8>(face.capacity())?)?;
                }
                Ok(bytes)
            }
            Self::Eraser { samples, .. } => allocation_bytes::<StrokeSample>(samples.capacity()),
            Self::Rectangle(_)
            | Self::Ellipse(_)
            | Self::Arrow(_)
            | Self::Step(_)
            | Self::Blur { .. }
            | Self::Highlight { .. }
            | Self::BlurHighlight { .. }
            | Self::SmartCensor
            | Self::Pixelate { .. }
            | Self::StrongBlur { .. }
            | Self::StrongPixelate { .. } => Ok(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneObject {
    pub id: ObjectId,
    pub transform: Affine<Local, GlobalLogical>,
    pub local_bounds: Rect<Local>,
    pub visible: bool,
    pub locked: bool,
    pub payload: SceneObjectPayload,
}

impl SceneObject {
    pub fn new(
        transform: Affine<Local, GlobalLogical>,
        local_bounds: Rect<Local>,
        payload: SceneObjectPayload,
    ) -> Result<Self, CoreError> {
        let object = Self {
            id: ObjectId::new(),
            transform,
            local_bounds,
            visible: true,
            locked: false,
            payload,
        };
        object.validate(usize::MAX)?;
        Ok(object)
    }

    #[must_use]
    pub const fn kind(&self) -> SceneObjectKind {
        self.payload.kind()
    }

    #[must_use]
    pub fn global_bounds(&self) -> Rect<GlobalLogical> {
        self.transform
            .transform_rect_bounds(self.visual_local_bounds())
    }

    /// The step's local bounds retain its circle geometry; its pointer can
    /// extend beyond that circle and must participate in culling and redraws.
    #[must_use]
    pub fn visual_local_bounds(&self) -> Rect<Local> {
        if let SceneObjectPayload::Step(StepObject {
            start: Some(start), ..
        }) = &self.payload
        {
            return Rect {
                min: Point::new(
                    self.local_bounds.min.x.min(start.x),
                    self.local_bounds.min.y.min(start.y),
                ),
                max: Point::new(
                    self.local_bounds.max.x.max(start.x),
                    self.local_bounds.max.y.max(start.y),
                ),
            };
        }
        self.local_bounds
    }

    pub fn validate(&self, maximum_text_bytes: usize) -> Result<(), CoreError> {
        self.transform.validate()?;
        self.transform.inverse()?;
        self.local_bounds.min.validate()?;
        self.local_bounds.max.validate()?;
        if self.local_bounds.is_empty() {
            return Err(CoreError::InvalidGeometry(
                "scene object bounds must be non-empty",
            ));
        }
        self.payload.validate(maximum_text_bytes)
    }

    /// Checked logical retained size of this object, including every nested
    /// vector and string allocation owned by its payload.
    pub fn retained_memory_bytes(&self) -> Result<u64, CoreError> {
        let mut bytes = type_bytes::<Self>()?;
        checked_add_memory(&mut bytes, self.payload.retained_heap_bytes()?)?;
        Ok(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMode {
    Replace,
    Add,
    Toggle,
}

/// One-step annotation z-order movement. Scene objects are stored from back
/// to front, so `Forward` moves selected objects toward the end of the scene
/// and `Backward` moves them toward the beginning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZOrderDirection {
    Forward,
    Backward,
    Front,
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    pub region_ids: Vec<RegionId>,
    pub object_ids: Vec<ObjectId>,
}

impl Selection {
    pub fn select_region(&mut self, id: RegionId, mode: SelectionMode) {
        self.object_ids.clear();
        apply_selection(&mut self.region_ids, id, mode);
    }

    pub fn select_object(&mut self, id: ObjectId, mode: SelectionMode) {
        self.region_ids.clear();
        apply_selection(&mut self.object_ids, id, mode);
    }

    pub fn clear(&mut self) {
        self.region_ids.clear();
        self.object_ids.clear();
    }
}

fn apply_selection<T: Copy + PartialEq>(selection: &mut Vec<T>, id: T, mode: SelectionMode) {
    match mode {
        SelectionMode::Replace => {
            selection.clear();
            selection.push(id);
        }
        SelectionMode::Add => {
            if !selection.contains(&id) {
                selection.push(id);
            }
        }
        SelectionMode::Toggle => {
            if let Some(index) = selection.iter().position(|candidate| *candidate == id) {
                selection.remove(index);
            } else {
                selection.push(id);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedRegion {
    pub index: usize,
    pub region: CaptureRegion,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedObject {
    pub index: usize,
    pub object: SceneObject,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegionTransform {
    pub id: RegionId,
    pub before: Rect<GlobalLogical>,
    pub after: Rect<GlobalLogical>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectTransform {
    pub id: ObjectId,
    pub before: Affine<Local, GlobalLogical>,
    pub after: Affine<Local, GlobalLogical>,
}

/// Result of closing one direct text-edit transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEditOutcome {
    /// The retained object already matched the session's opening state.
    Unchanged,
    /// One semantic history entry was committed, or a newly-created object's
    /// existing add entry was replaced with its final shaped state.
    Committed,
    /// An empty/pristine text object was removed.
    Discarded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextEditOrigin {
    Existing,
    NewlyAdded,
}

/// Opaque capability for one direct text-edit transaction.
///
/// Callers can update the visible draft repeatedly without creating history
/// entries, then close the session once. All retained content stays private so
/// ordinary debug output cannot disclose annotation text.
pub struct TextEditSession {
    token: Uuid,
    document_session_id: Uuid,
    object_id: ObjectId,
}

#[derive(Clone)]
struct ActiveTextEdit {
    token: Uuid,
    object_index: usize,
    before: SceneObject,
    origin: TextEditOrigin,
    retained_bytes: u64,
}

impl fmt::Debug for ActiveTextEdit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ActiveTextEdit")
            .field("object_id", &self.before.id)
            .field("origin", &self.origin)
            .field("retained_bytes", &self.retained_bytes)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TextEditSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TextEditSession")
            .field("object_id", &self.object_id)
            .finish_non_exhaustive()
    }
}

impl TextEditSession {
    #[must_use]
    pub const fn object_id(&self) -> ObjectId {
        self.object_id
    }
}

/// Semantic edit commands retain enough information for exact undo and redo.
#[derive(Debug, Clone, PartialEq)]
pub enum EditCommand {
    AddRegion(IndexedRegion),
    DeleteRegions(Vec<IndexedRegion>),
    TransformRegions(Vec<RegionTransform>),
    AddObject(IndexedObject),
    AddObjects(Vec<IndexedObject>),
    DeleteObjects(Vec<IndexedObject>),
    DeleteObjectsAndCompactSteps {
        objects: Vec<IndexedObject>,
        relabels: Vec<StepRelabel>,
        before_next: [i64; 10],
        after_next: [i64; 10],
    },
    TransformObjects(Vec<ObjectTransform>),
    ReplaceObjectPayload {
        id: ObjectId,
        before: SceneObjectPayload,
        after: SceneObjectPayload,
    },
    EditText {
        id: ObjectId,
        before: SceneObjectPayload,
        after: SceneObjectPayload,
        before_bounds: Rect<Local>,
        after_bounds: Rect<Local>,
        before_transform: Affine<Local, GlobalLogical>,
        after_transform: Affine<Local, GlobalLogical>,
    },
    ReorderObject {
        id: ObjectId,
        before: usize,
        after: usize,
    },
    /// Replaces the complete stable object order in one semantic history
    /// command. Keeping both identifier sequences makes grouped one-step
    /// movement exactly reversible without cloning any scene payload.
    ReorderObjects {
        before: Vec<ObjectId>,
        after: Vec<ObjectId>,
    },
    AllocateStep {
        object: IndexedObject,
        before_next: [i64; 10],
        after_next: [i64; 10],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepRelabel {
    pub id: ObjectId,
    pub before: i64,
    pub after: i64,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    command: EditCommand,
    retained_bytes: u64,
}

#[derive(Debug, Clone)]
struct History {
    undo: VecDeque<HistoryEntry>,
    redo: VecDeque<HistoryEntry>,
    limit: usize,
    retained_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryPlan {
    evict_undo_front: usize,
    incoming_retained_bytes: u64,
}

impl History {
    fn new(limit: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            limit,
            retained_bytes: 0,
        }
    }

    fn push_undo(&mut self, entry: HistoryEntry) -> Result<(), CoreError> {
        self.retained_bytes = self
            .retained_bytes
            .checked_add(entry.retained_bytes)
            .ok_or_else(scene_memory_overflow)?;
        self.undo.push_back(entry);
        Ok(())
    }

    fn push_redo(&mut self, entry: HistoryEntry) -> Result<(), CoreError> {
        self.retained_bytes = self
            .retained_bytes
            .checked_add(entry.retained_bytes)
            .ok_or_else(scene_memory_overflow)?;
        self.redo.push_back(entry);
        Ok(())
    }

    fn pop_undo(&mut self) -> Result<Option<HistoryEntry>, CoreError> {
        self.pop_accounted(true)
    }

    fn pop_redo(&mut self) -> Result<Option<HistoryEntry>, CoreError> {
        self.pop_accounted(false)
    }

    fn pop_accounted(&mut self, undo: bool) -> Result<Option<HistoryEntry>, CoreError> {
        let entry = if undo {
            self.undo.pop_back()
        } else {
            self.redo.pop_back()
        };
        if let Some(entry) = &entry {
            self.retained_bytes = self
                .retained_bytes
                .checked_sub(entry.retained_bytes)
                .ok_or(CoreError::InvalidCommand(
                    "history byte accounting underflow",
                ))?;
        }
        Ok(entry)
    }

    fn clear_redo(&mut self) -> Result<(), CoreError> {
        while let Some(entry) = self.redo.pop_back() {
            self.retained_bytes = self
                .retained_bytes
                .checked_sub(entry.retained_bytes)
                .ok_or(CoreError::InvalidCommand(
                    "history byte accounting underflow",
                ))?;
        }
        Ok(())
    }

    fn evict_oldest(&mut self) -> Result<bool, CoreError> {
        let entry = self.undo.pop_front().or_else(|| self.redo.pop_front());
        let Some(entry) = entry else {
            return Ok(false);
        };
        self.retained_bytes = self
            .retained_bytes
            .checked_sub(entry.retained_bytes)
            .ok_or(CoreError::InvalidCommand(
                "history byte accounting underflow",
            ))?;
        Ok(true)
    }

    fn evict_undo_front(&mut self) -> Result<(), CoreError> {
        let Some(entry) = self.undo.pop_front() else {
            return Err(CoreError::InvalidCommand(
                "planned undo history entry disappeared",
            ));
        };
        self.retained_bytes = self
            .retained_bytes
            .checked_sub(entry.retained_bytes)
            .ok_or(CoreError::InvalidCommand(
                "history byte accounting underflow",
            ))?;
        Ok(())
    }

    fn entry_count(&self) -> usize {
        self.undo.len().saturating_add(self.redo.len())
    }
}

/// Mutable retained editor state. Source pixels intentionally live outside this type.
#[derive(Debug, Clone)]
pub struct EditorDocument {
    pub session_id: Uuid,
    pub capture_regions: Vec<CaptureRegion>,
    pub scene_objects: Vec<SceneObject>,
    pub selection: Selection,
    pub active_tool: ToolKind,
    step_counters: [i64; 10],
    active_profile: u8,
    history: History,
    maximum_scene_items: usize,
    maximum_text_bytes: usize,
    maximum_retained_memory_bytes: u64,
    active_text_edit: Option<ActiveTextEdit>,
}

impl EditorDocument {
    pub fn from_config(config: &Config) -> Result<Self, CoreError> {
        config.validate()?;
        let mut document = Self::new_with_retained_memory_limit(
            config.editor.step_counter_start,
            config.editor.undo_limit,
            config.limits.maximum_scene_objects,
            config.limits.maximum_text_bytes,
            config.limits.maximum_retained_scene_memory_bytes(),
        );
        let tool = config.editor.default_tool.into();
        let qr_disabled = config.editor.default_tool == DefaultTool::Qr
            && config.editor.disabled_tools.contains(&DisabledTool::Qr);
        document.active_tool = if !qr_disabled
            && config
                .editor
                .tool_enabled(tool, config.tools.rectangle.shape)
        {
            tool
        } else {
            ToolKind::Region
        };
        Ok(document)
    }

    #[must_use]
    pub fn new(
        step_counter_start: i64,
        history_limit: usize,
        maximum_scene_objects: usize,
        maximum_text_bytes: usize,
    ) -> Self {
        Self::new_with_retained_memory_limit(
            step_counter_start,
            history_limit,
            maximum_scene_objects,
            maximum_text_bytes,
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES,
        )
    }

    /// Constructs a document with an explicit aggregate current-scene plus
    /// undo/redo memory ceiling. Primarily useful to embedders and focused
    /// resource-boundary tests; normal applications should use `from_config`.
    #[must_use]
    pub fn new_with_retained_memory_limit(
        step_counter_start: i64,
        history_limit: usize,
        maximum_scene_items: usize,
        maximum_text_bytes: usize,
        maximum_retained_memory_bytes: u64,
    ) -> Self {
        Self {
            session_id: Uuid::new_v4(),
            capture_regions: Vec::new(),
            scene_objects: Vec::new(),
            selection: Selection::default(),
            active_tool: ToolKind::Region,
            step_counters: [step_counter_start; 10],
            active_profile: 0,
            history: History::new(history_limit.max(1)),
            maximum_scene_items,
            maximum_text_bytes,
            maximum_retained_memory_bytes: maximum_retained_memory_bytes.max(1),
            active_text_edit: None,
        }
    }

    pub fn set_active_profile(&mut self, profile: u8) -> Result<(), CoreError> {
        if profile > 9 {
            return Err(CoreError::InvalidCommand("profile must be 0 through 9"));
        }
        self.active_profile = profile;
        Ok(())
    }

    #[must_use]
    pub const fn next_step_number(&self) -> i64 {
        self.step_counters[self.active_profile as usize]
    }

    pub fn set_active_tool(&mut self, tool: ToolKind) {
        self.active_tool = tool;
    }

    pub fn add_region(&mut self, rect: Rect<GlobalLogical>) -> Result<RegionId, CoreError> {
        let region = CaptureRegion::new(rect)?;
        let id = region.id;
        self.execute(EditCommand::AddRegion(IndexedRegion {
            index: self.capture_regions.len(),
            region,
        }))?;
        Ok(id)
    }

    pub fn add_object(&mut self, object: SceneObject) -> Result<ObjectId, CoreError> {
        let id = object.id;
        self.execute(EditCommand::AddObject(IndexedObject {
            index: self.scene_objects.len(),
            object,
        }))?;
        Ok(id)
    }

    pub fn add_objects(&mut self, objects: Vec<SceneObject>) -> Result<Vec<ObjectId>, CoreError> {
        if objects.is_empty() {
            return Ok(Vec::new());
        }
        let start = self.scene_objects.len();
        let ids = objects.iter().map(|object| object.id).collect::<Vec<_>>();
        let indexed = objects
            .into_iter()
            .enumerate()
            .map(|(offset, object)| IndexedObject {
                index: start + offset,
                object,
            })
            .collect();
        self.execute(EditCommand::AddObjects(indexed))?;
        Ok(ids)
    }

    pub fn allocate_step(
        &mut self,
        transform: Affine<Local, GlobalLogical>,
        local_bounds: Rect<Local>,
        fill_color: Rgba,
        text_color: Rgba,
    ) -> Result<(ObjectId, i64), CoreError> {
        let label = self.next_step_number();
        let object = SceneObject::new(
            transform,
            local_bounds,
            SceneObjectPayload::Step(StepObject {
                profile: self.active_profile,
                start: None,
                label,
                fill_color,
                text_color,
            }),
        )?;
        let id = self.add_step_object(object)?;
        Ok((id, label))
    }

    /// Allocates a label in the active profile for a newly placed step.
    pub fn add_step_object(&mut self, mut object: SceneObject) -> Result<ObjectId, CoreError> {
        let SceneObjectPayload::Step(step) = &mut object.payload else {
            return Err(CoreError::InvalidCommand("expected a step object"));
        };
        step.profile = self.active_profile;
        step.label = self.next_step_number();
        let mut after_next = self.step_counters;
        after_next[usize::from(self.active_profile)] =
            step.label.checked_add(1).ok_or(CoreError::StepOverflow)?;
        let id = object.id;
        self.execute(EditCommand::AllocateStep {
            object: IndexedObject {
                index: self.scene_objects.len(),
                object,
            },
            before_next: self.step_counters,
            after_next,
        })?;
        Ok(id)
    }

    pub fn delete_regions(&mut self, ids: &[RegionId]) -> Result<(), CoreError> {
        let mut removed = indexed_regions(&self.capture_regions, ids)?;
        removed.sort_by_key(|item| item.index);
        self.execute(EditCommand::DeleteRegions(removed))
    }

    pub fn delete_objects(&mut self, ids: &[ObjectId]) -> Result<(), CoreError> {
        let mut removed = indexed_objects(&self.scene_objects, ids)?;
        removed.sort_by_key(|item| item.index);
        if !removed
            .iter()
            .any(|item| matches!(item.object.payload, SceneObjectPayload::Step(_)))
        {
            return self.execute(EditCommand::DeleteObjects(removed));
        }

        let removed_ids = removed
            .iter()
            .map(|item| item.object.id)
            .collect::<Vec<_>>();
        let mut after_next = self.step_counters;
        let mut relabels = Vec::new();
        for profile in 0..10_u8 {
            // Compact only sequences from which a step was actually removed.
            if !removed.iter().any(|item| {
                matches!(&item.object.payload,
                SceneObjectPayload::Step(step) if step.profile == profile)
            }) {
                continue;
            }
            let steps = self
                .scene_objects
                .iter()
                .filter_map(|object| match &object.payload {
                    SceneObjectPayload::Step(step) if step.profile == profile => {
                        Some((object.id, step.label))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let start = steps
                .iter()
                .map(|(_, label)| *label)
                .min()
                .unwrap_or(after_next[usize::from(profile)]);
            let mut retained = steps
                .into_iter()
                .filter(|(id, _)| !removed_ids.contains(id))
                .collect::<Vec<_>>();
            retained.sort_by_key(|(_, label)| *label);
            let count = i64::try_from(retained.len()).map_err(|_| CoreError::StepOverflow)?;
            after_next[usize::from(profile)] =
                start.checked_add(count).ok_or(CoreError::StepOverflow)?;
            for (index, (id, before)) in retained.into_iter().enumerate() {
                let offset = i64::try_from(index).map_err(|_| CoreError::StepOverflow)?;
                let after = start.checked_add(offset).ok_or(CoreError::StepOverflow)?;
                relabels.push(StepRelabel { id, before, after });
            }
        }
        self.execute(EditCommand::DeleteObjectsAndCompactSteps {
            objects: removed,
            relabels,
            before_next: self.step_counters,
            after_next,
        })
    }

    pub fn transform_region(
        &mut self,
        id: RegionId,
        after: Rect<GlobalLogical>,
    ) -> Result<(), CoreError> {
        let before = self.region(id)?.rect;
        self.execute(EditCommand::TransformRegions(vec![RegionTransform {
            id,
            before,
            after,
        }]))
    }

    pub fn transform_object(
        &mut self,
        id: ObjectId,
        after: Affine<Local, GlobalLogical>,
    ) -> Result<(), CoreError> {
        let before = self.object(id)?.transform;
        self.execute(EditCommand::TransformObjects(vec![ObjectTransform {
            id,
            before,
            after,
        }]))
    }

    pub fn replace_object_payload(
        &mut self,
        id: ObjectId,
        after: SceneObjectPayload,
    ) -> Result<(), CoreError> {
        let before = self.object(id)?.payload.clone();
        self.execute(EditCommand::ReplaceObjectPayload { id, before, after })
    }

    pub fn edit_text(&mut self, id: ObjectId, text: String) -> Result<(), CoreError> {
        let object = self.object(id)?;
        let before_bounds = object.local_bounds;
        let SceneObjectPayload::Text(mut text_object) = object.payload.clone() else {
            return Err(CoreError::WrongObjectKind);
        };
        text_object.text = text;
        let after_bounds = fallback_text_bounds(&text_object, before_bounds)?;
        self.edit_text_layout(id, text_object, after_bounds)
    }

    /// Applies text content, session-resolved font identities, and measured
    /// local bounds as one semantic history command.
    pub fn edit_text_layout(
        &mut self,
        id: ObjectId,
        after_text: TextObject,
        after_bounds: Rect<Local>,
    ) -> Result<(), CoreError> {
        let transform = self.object(id)?.transform;
        self.edit_text_layout_and_transform(id, after_text, after_bounds, transform)
    }

    /// Applies text content, measured local bounds, and placement as one
    /// semantic history command. This is used by side-handle reflow because a
    /// handle crossing the fixed edge also mirrors the text placement.
    pub fn edit_text_layout_and_transform(
        &mut self,
        id: ObjectId,
        after_text: TextObject,
        after_bounds: Rect<Local>,
        after_transform: Affine<Local, GlobalLogical>,
    ) -> Result<(), CoreError> {
        let object = self.object(id)?;
        let before = object.payload.clone();
        let before_bounds = object.local_bounds;
        let before_transform = object.transform;
        if !matches!(before, SceneObjectPayload::Text(_)) {
            return Err(CoreError::WrongObjectKind);
        }
        let after = SceneObjectPayload::Text(after_text);
        self.execute(EditCommand::EditText {
            id,
            before,
            after,
            before_bounds,
            after_bounds,
            before_transform,
            after_transform,
        })
    }

    /// Begins a transaction for an already-retained text object.
    ///
    /// Repeated draft updates remain visible but do not enter undo history.
    /// [`Self::finish_text_edit_session`] closes the transaction with at most
    /// one semantic entry.
    pub fn begin_text_edit_session(&mut self, id: ObjectId) -> Result<TextEditSession, CoreError> {
        self.begin_text_edit_session_with_origin(id, TextEditOrigin::Existing)
    }

    /// Begins the first direct-edit transaction immediately after a text
    /// object's creation command. The existing `AddObject` entry is protected
    /// and replaced with the final shaped object when the session closes.
    pub fn begin_new_text_edit_session(
        &mut self,
        id: ObjectId,
    ) -> Result<TextEditSession, CoreError> {
        self.begin_text_edit_session_with_origin(id, TextEditOrigin::NewlyAdded)
    }

    fn begin_text_edit_session_with_origin(
        &mut self,
        id: ObjectId,
        origin: TextEditOrigin,
    ) -> Result<TextEditSession, CoreError> {
        if self.active_text_edit.is_some() {
            return Err(CoreError::InvalidCommand(
                "a text edit session is already active",
            ));
        }
        let object_index = self
            .scene_objects
            .iter()
            .position(|object| object.id == id)
            .ok_or_else(|| CoreError::MissingObject(id.to_string()))?;
        let object = &self.scene_objects[object_index];
        if !matches!(object.payload, SceneObjectPayload::Text(_)) {
            return Err(CoreError::WrongObjectKind);
        }
        if origin == TextEditOrigin::NewlyAdded {
            self.validate_new_text_edit_entry(object_index, object)?;
        }

        // The opening snapshot remains live for the complete transaction, so
        // reserve its normalized retained size before cloning any content.
        let snapshot_bytes = normalized_text_snapshot_retained_memory_bytes(object)?;
        self.ensure_additional_retained_memory_fits(snapshot_bytes)?;

        let mut before = object.clone();
        let SceneObjectPayload::Text(before_text) = &mut before.payload else {
            return Err(CoreError::WrongObjectKind);
        };
        normalize_text_storage(before_text);
        let retained_bytes = before.retained_memory_bytes()?;
        debug_assert_eq!(retained_bytes, snapshot_bytes);
        self.ensure_additional_retained_memory_fits(retained_bytes)?;

        let token = Uuid::new_v4();
        self.active_text_edit = Some(ActiveTextEdit {
            token,
            object_index,
            before,
            origin,
            retained_bytes,
        });
        Ok(TextEditSession {
            token,
            document_session_id: self.session_id,
            object_id: id,
        })
    }

    /// Replaces the visible draft for an active direct-edit transaction.
    /// Validation and retained-memory planning complete before document state
    /// changes, so a rejected keystroke leaves scene and history untouched.
    pub fn update_text_edit_session(
        &mut self,
        session: &TextEditSession,
        mut after_text: TextObject,
        after_bounds: Rect<Local>,
    ) -> Result<(), CoreError> {
        let index = self.validate_text_edit_session(session)?;
        normalize_text_storage(&mut after_text);
        let current = &self.scene_objects[index];
        let candidate = SceneObject {
            id: current.id,
            transform: current.transform,
            local_bounds: after_bounds,
            visible: current.visible,
            locked: current.locked,
            payload: SceneObjectPayload::Text(after_text),
        };
        candidate.validate(self.maximum_text_bytes)?;

        let current_scene = self.scene_retained_memory_bytes()?;
        let candidate_scene = replace_object_scene_bytes(current_scene, current, &candidate)?;
        let active = self.active_text_edit_state()?;
        self.ensure_active_draft_fits(candidate_scene, active.retained_bytes)?;
        let _ = self.plan_text_edit_finish(active, &candidate, candidate_scene, false)?;

        self.scene_objects[index] = candidate;
        Ok(())
    }

    /// Closes one direct-edit transaction.
    ///
    /// `discard` is intended for a pristine placeholder or an empty final
    /// value. Existing text is deleted as one reversible command; a newly
    /// created placeholder is collapsed together with its protected add entry.
    pub fn finish_text_edit_session(
        &mut self,
        session: &TextEditSession,
        discard: bool,
    ) -> Result<TextEditOutcome, CoreError> {
        let index = self.validate_text_edit_session(session)?;
        let current_scene = self.scene_retained_memory_bytes()?;
        let active = self.active_text_edit_state()?;
        self.ensure_active_draft_fits(current_scene, active.retained_bytes)?;
        let origin = active.origin;
        let unchanged = self.scene_objects[index] == active.before;
        let plan =
            self.plan_text_edit_finish(active, &self.scene_objects[index], current_scene, discard)?;
        let retained_bytes = plan.incoming_retained_bytes;

        match (origin, discard) {
            (TextEditOrigin::NewlyAdded, true) => {
                debug_assert_eq!(plan.evict_undo_front, 0);
                let active_entry = self.history.pop_undo()?.ok_or(CoreError::InvalidCommand(
                    "active text creation history entry disappeared",
                ))?;
                debug_assert!(matches!(active_entry.command, EditCommand::AddObject(_)));
                drop(active_entry);
                drop(self.take_active_text_edit_state()?);
                self.scene_objects.remove(index);
                self.normalize_scene_storage();
                self.prune_selection();
                Ok(TextEditOutcome::Discarded)
            }
            (TextEditOrigin::NewlyAdded, false) => {
                self.apply_undo_front_evictions(plan)?;
                let active_entry = self.history.pop_undo()?.ok_or(CoreError::InvalidCommand(
                    "active text creation history entry disappeared",
                ))?;
                debug_assert!(matches!(active_entry.command, EditCommand::AddObject(_)));
                drop(active_entry);
                drop(self.take_active_text_edit_state()?);
                let mut current = self.scene_objects[index].clone();
                if let SceneObjectPayload::Text(text) = &mut current.payload {
                    normalize_text_storage(text);
                }
                let command = EditCommand::AddObject(IndexedObject {
                    index,
                    object: current,
                });
                debug_assert_eq!(command.retained_memory_bytes().ok(), Some(retained_bytes));
                self.history.push_undo(HistoryEntry {
                    command,
                    retained_bytes,
                })?;
                Ok(TextEditOutcome::Committed)
            }
            (TextEditOrigin::Existing, true) => {
                self.history.clear_redo()?;
                self.apply_undo_front_evictions(plan)?;
                let snapshot = self.take_active_text_edit_state()?;
                let command = EditCommand::DeleteObjects(vec![IndexedObject {
                    index,
                    object: snapshot.before,
                }]);
                debug_assert_eq!(command.retained_memory_bytes().ok(), Some(retained_bytes));
                self.history.push_undo(HistoryEntry {
                    command,
                    retained_bytes,
                })?;
                self.scene_objects.remove(index);
                self.normalize_scene_storage();
                self.prune_selection();
                Ok(TextEditOutcome::Discarded)
            }
            (TextEditOrigin::Existing, false) if unchanged => {
                debug_assert_eq!(plan.evict_undo_front, 0);
                drop(self.take_active_text_edit_state()?);
                Ok(TextEditOutcome::Unchanged)
            }
            (TextEditOrigin::Existing, false) => {
                self.history.clear_redo()?;
                self.apply_undo_front_evictions(plan)?;
                let snapshot = self.take_active_text_edit_state()?;
                let after_bounds = self.scene_objects[index].local_bounds;
                let mut after = self.scene_objects[index].payload.clone();
                if let SceneObjectPayload::Text(text) = &mut after {
                    normalize_text_storage(text);
                }
                let command = EditCommand::EditText {
                    id: session.object_id,
                    before: snapshot.before.payload,
                    after,
                    before_bounds: snapshot.before.local_bounds,
                    after_bounds,
                    before_transform: snapshot.before.transform,
                    after_transform: self.scene_objects[index].transform,
                };
                debug_assert_eq!(command.retained_memory_bytes().ok(), Some(retained_bytes));
                self.history.push_undo(HistoryEntry {
                    command,
                    retained_bytes,
                })?;
                Ok(TextEditOutcome::Committed)
            }
        }
    }

    /// Cancels a direct-edit transaction without adding history. Existing
    /// text is restored exactly; a newly-created placeholder is collapsed with
    /// its protected creation entry.
    pub fn cancel_text_edit_session(&mut self, session: &TextEditSession) -> Result<(), CoreError> {
        let index = self.validate_text_edit_session(session)?;
        let origin = self.active_text_edit_state()?.origin;
        match origin {
            TextEditOrigin::Existing => {
                let snapshot = self.take_active_text_edit_state()?;
                self.scene_objects[index] = snapshot.before;
                self.normalize_scene_storage();
            }
            TextEditOrigin::NewlyAdded => {
                let active_entry = self.history.pop_undo()?.ok_or(CoreError::InvalidCommand(
                    "active text creation history entry disappeared",
                ))?;
                debug_assert!(matches!(active_entry.command, EditCommand::AddObject(_)));
                drop(active_entry);
                drop(self.take_active_text_edit_state()?);
                self.scene_objects.remove(index);
                self.normalize_scene_storage();
                self.prune_selection();
            }
        }
        Ok(())
    }

    fn active_text_edit_state(&self) -> Result<&ActiveTextEdit, CoreError> {
        self.active_text_edit
            .as_ref()
            .ok_or(CoreError::InvalidCommand(
                "text edit session does not belong to this document",
            ))
    }

    fn take_active_text_edit_state(&mut self) -> Result<ActiveTextEdit, CoreError> {
        self.active_text_edit
            .take()
            .ok_or(CoreError::InvalidCommand(
                "text edit session does not belong to this document",
            ))
    }

    fn validate_text_edit_session(&self, session: &TextEditSession) -> Result<usize, CoreError> {
        let Some(active) = self.active_text_edit.as_ref() else {
            return Err(CoreError::InvalidCommand(
                "text edit session does not belong to this document",
            ));
        };
        if session.document_session_id != self.session_id || active.token != session.token {
            return Err(CoreError::InvalidCommand(
                "text edit session does not belong to this document",
            ));
        }
        let Some(object) = self.scene_objects.get(active.object_index) else {
            return Err(CoreError::InvalidCommand(
                "text edit target index changed during the session",
            ));
        };
        if object.id != session.object_id
            || object.id != active.before.id
            || object.transform != active.before.transform
            || object.visible != active.before.visible
            || object.locked != active.before.locked
        {
            return Err(CoreError::InvalidCommand(
                "text edit target changed during the session",
            ));
        }
        if !matches!(object.payload, SceneObjectPayload::Text(_)) {
            return Err(CoreError::WrongObjectKind);
        }
        if active.origin == TextEditOrigin::NewlyAdded {
            self.validate_new_text_edit_entry(active.object_index, &active.before)?;
        }
        Ok(active.object_index)
    }

    fn validate_new_text_edit_entry(
        &self,
        index: usize,
        before: &SceneObject,
    ) -> Result<(), CoreError> {
        if !self.history.redo.is_empty() {
            return Err(CoreError::InvalidCommand(
                "new text edit must start on a fresh history branch",
            ));
        }
        let Some(entry) = self.history.undo.back() else {
            return Err(CoreError::InvalidCommand(
                "new text edit requires the active object creation entry",
            ));
        };
        match &entry.command {
            EditCommand::AddObject(item) if item.index == index && item.object == *before => Ok(()),
            _ => Err(CoreError::InvalidCommand(
                "new text edit requires the active object creation entry",
            )),
        }
    }

    fn plan_text_edit_finish(
        &self,
        active: &ActiveTextEdit,
        current: &SceneObject,
        current_scene: u64,
        discard: bool,
    ) -> Result<HistoryPlan, CoreError> {
        let before_scene = replace_object_scene_bytes(current_scene, current, &active.before)?;
        match (active.origin, discard) {
            (TextEditOrigin::NewlyAdded, true) => Ok(HistoryPlan {
                evict_undo_front: 0,
                incoming_retained_bytes: 0,
            }),
            (TextEditOrigin::NewlyAdded, false) => {
                let replacement_bytes = add_object_command_retained_memory_bytes(current)?;
                self.plan_new_text_entry_replacement(current_scene, replacement_bytes)
            }
            (TextEditOrigin::Existing, true) => self.plan_new_history_entry(
                current_scene.max(before_scene),
                delete_one_object_command_retained_memory_bytes(&active.before)?,
            ),
            (TextEditOrigin::Existing, false) if current == &active.before => Ok(HistoryPlan {
                evict_undo_front: 0,
                incoming_retained_bytes: 0,
            }),
            (TextEditOrigin::Existing, false) => self.plan_new_history_entry(
                current_scene.max(before_scene),
                edit_text_command_retained_memory_bytes(&active.before.payload, &current.payload)?,
            ),
        }
    }

    fn plan_new_history_entry(
        &self,
        scene_peak: u64,
        incoming_bytes: u64,
    ) -> Result<HistoryPlan, CoreError> {
        self.ensure_command_fits(scene_peak, incoming_bytes)?;
        let mut history_bytes = self
            .history
            .undo
            .iter()
            .try_fold(0_u64, |total, entry| {
                total
                    .checked_add(entry.retained_bytes)
                    .ok_or_else(scene_memory_overflow)
            })?
            .checked_add(incoming_bytes)
            .ok_or_else(scene_memory_overflow)?;
        let mut history_count = self
            .history
            .undo
            .len()
            .checked_add(1)
            .ok_or_else(scene_item_count_overflow)?;
        let mut evictions = 0;
        for entry in &self.history.undo {
            if history_count <= self.history.limit
                && scene_peak
                    .checked_add(history_bytes)
                    .ok_or_else(scene_memory_overflow)?
                    <= self.maximum_retained_memory_bytes
            {
                break;
            }
            history_bytes = history_bytes.checked_sub(entry.retained_bytes).ok_or(
                CoreError::InvalidCommand("history byte accounting underflow"),
            )?;
            history_count = history_count.saturating_sub(1);
            evictions += 1;
        }
        self.ensure_planned_history_fits(scene_peak, history_bytes, history_count)?;
        Ok(HistoryPlan {
            evict_undo_front: evictions,
            incoming_retained_bytes: incoming_bytes,
        })
    }

    fn plan_new_text_entry_replacement(
        &self,
        scene_peak: u64,
        replacement_bytes: u64,
    ) -> Result<HistoryPlan, CoreError> {
        self.ensure_command_fits(scene_peak, replacement_bytes)?;
        let active = self.history.undo.back().ok_or(CoreError::InvalidCommand(
            "active text creation history entry disappeared",
        ))?;
        let mut history_bytes = self
            .history
            .retained_bytes
            .checked_sub(active.retained_bytes)
            .and_then(|bytes| bytes.checked_add(replacement_bytes))
            .ok_or_else(scene_memory_overflow)?;
        let mut history_count = self.history.entry_count();
        let mut evictions = 0;
        for entry in self.history.undo.iter().take(self.history.undo.len() - 1) {
            if history_count <= self.history.limit
                && scene_peak
                    .checked_add(history_bytes)
                    .ok_or_else(scene_memory_overflow)?
                    <= self.maximum_retained_memory_bytes
            {
                break;
            }
            history_bytes = history_bytes.checked_sub(entry.retained_bytes).ok_or(
                CoreError::InvalidCommand("history byte accounting underflow"),
            )?;
            history_count = history_count.saturating_sub(1);
            evictions += 1;
        }
        self.ensure_planned_history_fits(scene_peak, history_bytes, history_count)?;
        Ok(HistoryPlan {
            evict_undo_front: evictions,
            incoming_retained_bytes: replacement_bytes,
        })
    }

    fn ensure_active_draft_fits(
        &self,
        scene_bytes: u64,
        active_snapshot_bytes: u64,
    ) -> Result<(), CoreError> {
        let required = scene_bytes
            .checked_add(self.history.retained_bytes)
            .and_then(|bytes| bytes.checked_add(active_snapshot_bytes))
            .ok_or_else(scene_memory_overflow)?;
        if required > self.maximum_retained_memory_bytes {
            return Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                required,
                limit: self.maximum_retained_memory_bytes,
            });
        }
        Ok(())
    }

    fn ensure_additional_retained_memory_fits(
        &self,
        additional_bytes: u64,
    ) -> Result<(), CoreError> {
        let required = self
            .retained_memory_bytes()?
            .checked_add(additional_bytes)
            .ok_or_else(scene_memory_overflow)?;
        if required > self.maximum_retained_memory_bytes {
            return Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                required,
                limit: self.maximum_retained_memory_bytes,
            });
        }
        Ok(())
    }

    fn ensure_planned_history_fits(
        &self,
        scene_peak: u64,
        history_bytes: u64,
        history_count: usize,
    ) -> Result<(), CoreError> {
        let required = scene_peak
            .checked_add(history_bytes)
            .ok_or_else(scene_memory_overflow)?;
        if history_count > self.history.limit || required > self.maximum_retained_memory_bytes {
            return Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                required,
                limit: self.maximum_retained_memory_bytes,
            });
        }
        Ok(())
    }

    fn apply_undo_front_evictions(&mut self, plan: HistoryPlan) -> Result<(), CoreError> {
        for _ in 0..plan.evict_undo_front {
            self.history.evict_undo_front()?;
        }
        Ok(())
    }

    pub fn reorder_object(&mut self, id: ObjectId, after: usize) -> Result<(), CoreError> {
        if after >= self.scene_objects.len() {
            return Err(CoreError::InvalidCommand(
                "object reorder target is out of bounds",
            ));
        }
        let before = self
            .scene_objects
            .iter()
            .position(|object| object.id == id)
            .ok_or_else(|| CoreError::MissingObject(id.to_string()))?;
        self.execute(EditCommand::ReorderObject { id, before, after })
    }

    /// Moves every selected annotation exactly one z-order step while
    /// preserving the relative order of selected objects and of all other
    /// objects. Capture-region selection is deliberately ignored.
    pub fn reorder_selected_objects(
        &mut self,
        direction: ZOrderDirection,
    ) -> Result<bool, CoreError> {
        if self.selection.object_ids.is_empty() {
            return Ok(false);
        }
        let before = self
            .scene_objects
            .iter()
            .map(|object| object.id)
            .collect::<Vec<_>>();
        let mut after = before.clone();
        match direction {
            ZOrderDirection::Front => {
                after.sort_by_key(|id| self.selection.object_ids.contains(id));
            }
            ZOrderDirection::Back => {
                after.sort_by_key(|id| !self.selection.object_ids.contains(id));
            }
            ZOrderDirection::Forward => {
                for index in (0..after.len().saturating_sub(1)).rev() {
                    if self.selection.object_ids.contains(&after[index])
                        && !self.selection.object_ids.contains(&after[index + 1])
                    {
                        after.swap(index, index + 1);
                    }
                }
            }
            ZOrderDirection::Backward => {
                for index in 1..after.len() {
                    if self.selection.object_ids.contains(&after[index])
                        && !self.selection.object_ids.contains(&after[index - 1])
                    {
                        after.swap(index - 1, index);
                    }
                }
            }
        }
        if after == before {
            return Ok(false);
        }
        self.execute(EditCommand::ReorderObjects { before, after })?;
        Ok(true)
    }

    pub fn execute(&mut self, command: EditCommand) -> Result<(), CoreError> {
        self.ensure_no_active_text_edit()?;
        self.normalize_scene_storage();
        command.validate_apply(self)?;
        let scene_before = self.scene_retained_memory_bytes()?;
        let scene_after = command.scene_memory_after_apply(self, scene_before)?;
        let command_bytes = command.retained_memory_bytes()?;
        let scene_peak = scene_before.max(scene_after);
        self.ensure_command_fits(scene_peak, command_bytes)?;

        self.history.clear_redo()?;
        self.prepare_history_for_peak(scene_peak, command_bytes, 1)?;
        command.apply_validated(self);
        self.history.push_undo(HistoryEntry {
            command,
            retained_bytes: command_bytes,
        })?;
        self.prune_selection();
        Ok(())
    }

    pub fn undo(&mut self) -> Result<bool, CoreError> {
        self.ensure_no_active_text_edit()?;
        self.normalize_scene_storage();
        let Some(entry) = self.history.undo.back() else {
            return Ok(false);
        };
        entry.command.validate_revert(self)?;
        let scene_before = self.scene_retained_memory_bytes()?;
        let scene_after = entry
            .command
            .scene_memory_after_revert(self, scene_before)?;
        let scene_peak = scene_before.max(scene_after);
        self.ensure_command_fits(scene_peak, entry.retained_bytes)?;

        let Some(entry) = self.history.pop_undo()? else {
            return Err(CoreError::InvalidCommand(
                "validated undo entry disappeared",
            ));
        };
        self.prepare_history_for_peak(scene_peak, entry.retained_bytes, 1)?;
        entry.command.revert_validated(self);
        self.history.push_redo(entry)?;
        self.prune_selection();
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, CoreError> {
        self.ensure_no_active_text_edit()?;
        self.normalize_scene_storage();
        let Some(entry) = self.history.redo.back() else {
            return Ok(false);
        };
        entry.command.validate_apply(self)?;
        let scene_before = self.scene_retained_memory_bytes()?;
        let scene_after = entry.command.scene_memory_after_apply(self, scene_before)?;
        let scene_peak = scene_before.max(scene_after);
        self.ensure_command_fits(scene_peak, entry.retained_bytes)?;

        let Some(entry) = self.history.pop_redo()? else {
            return Err(CoreError::InvalidCommand(
                "validated redo entry disappeared",
            ));
        };
        self.prepare_history_for_peak(scene_peak, entry.retained_bytes, 1)?;
        entry.command.apply_validated(self);
        self.history.push_undo(entry)?;
        self.prune_selection();
        Ok(true)
    }

    #[must_use]
    pub fn history_depth(&self) -> (usize, usize) {
        (self.history.undo.len(), self.history.redo.len())
    }

    /// Returns the checked retained size of capture regions and scene objects,
    /// excluding editor-only selection and history bookkeeping.
    pub fn scene_retained_memory_bytes(&self) -> Result<u64, CoreError> {
        let mut bytes = allocation_bytes::<CaptureRegion>(self.capture_regions.capacity())?;
        checked_add_memory(
            &mut bytes,
            allocation_bytes::<SceneObject>(self.scene_objects.capacity())?,
        )?;
        for object in &self.scene_objects {
            checked_add_memory(&mut bytes, object.payload.retained_heap_bytes()?)?;
        }
        Ok(bytes)
    }

    /// Returns the checked aggregate current-scene, undo/redo, and active
    /// direct-edit snapshot byte count.
    pub fn retained_memory_bytes(&self) -> Result<u64, CoreError> {
        let mut bytes = self.scene_retained_memory_bytes()?;
        checked_add_memory(&mut bytes, self.history.retained_bytes)?;
        if let Some(active) = &self.active_text_edit {
            checked_add_memory(&mut bytes, active.retained_bytes)?;
        }
        Ok(bytes)
    }

    #[must_use]
    pub const fn history_retained_memory_bytes(&self) -> u64 {
        self.history.retained_bytes
    }

    #[must_use]
    pub const fn retained_memory_limit(&self) -> u64 {
        self.maximum_retained_memory_bytes
    }

    /// Clones only render/export state. Undo/redo commands and selection IDs
    /// are deliberately omitted so a redraw or worker handoff cannot duplicate
    /// the potentially much larger edit history.
    #[must_use]
    pub fn render_snapshot(&self) -> Self {
        let mut snapshot = Self {
            session_id: self.session_id,
            capture_regions: self.capture_regions.clone(),
            scene_objects: self.scene_objects.clone(),
            selection: Selection::default(),
            active_tool: self.active_tool,
            step_counters: self.step_counters,
            active_profile: self.active_profile,
            history: History::new(self.history.limit),
            maximum_scene_items: self.maximum_scene_items,
            maximum_text_bytes: self.maximum_text_bytes,
            maximum_retained_memory_bytes: self.maximum_retained_memory_bytes,
            active_text_edit: None,
        };
        snapshot.normalize_scene_storage();
        snapshot
    }

    /// Consuming counterpart to `render_snapshot` that drops editor-only
    /// bookkeeping without cloning the retained scene.
    #[must_use]
    pub fn into_render_snapshot(mut self) -> Self {
        self.selection.clear();
        self.history = History::new(self.history.limit);
        self.active_text_edit = None;
        self.normalize_scene_storage();
        self
    }

    pub fn region(&self, id: RegionId) -> Result<&CaptureRegion, CoreError> {
        self.capture_regions
            .iter()
            .find(|region| region.id == id)
            .ok_or_else(|| CoreError::MissingRegion(id.to_string()))
    }

    pub fn object(&self, id: ObjectId) -> Result<&SceneObject, CoreError> {
        self.scene_objects
            .iter()
            .find(|object| object.id == id)
            .ok_or_else(|| CoreError::MissingObject(id.to_string()))
    }

    fn validate_new_regions(&self, additional: usize) -> Result<(), CoreError> {
        let required = self
            .capture_regions
            .len()
            .checked_add(additional)
            .ok_or_else(scene_item_count_overflow)?;
        let limit = self.maximum_scene_items.max(1);
        if required > limit {
            return Err(CoreError::ResourceLimit {
                resource: "capture_regions",
                required: u64::try_from(required).unwrap_or(u64::MAX),
                limit: u64::try_from(limit).unwrap_or(u64::MAX),
            });
        }
        Ok(())
    }

    fn validate_new_objects(&self, additional: usize) -> Result<(), CoreError> {
        let required = self
            .scene_objects
            .len()
            .checked_add(additional)
            .ok_or_else(scene_item_count_overflow)?;
        if required > self.maximum_scene_items {
            return Err(CoreError::ResourceLimit {
                resource: "scene_objects",
                required: u64::try_from(required).unwrap_or(u64::MAX),
                limit: u64::try_from(self.maximum_scene_items).unwrap_or(u64::MAX),
            });
        }
        Ok(())
    }

    fn validate_new_object(&self, object: &SceneObject) -> Result<(), CoreError> {
        self.validate_new_objects(1)?;
        object.validate(self.maximum_text_bytes)
    }

    fn ensure_no_active_text_edit(&self) -> Result<(), CoreError> {
        if self.active_text_edit.is_some() {
            Err(CoreError::InvalidCommand(
                "semantic mutation is disabled during a text edit session",
            ))
        } else {
            Ok(())
        }
    }

    fn ensure_command_fits(&self, scene_bytes: u64, command_bytes: u64) -> Result<(), CoreError> {
        let required = scene_bytes
            .checked_add(command_bytes)
            .ok_or_else(scene_memory_overflow)?;
        if required > self.maximum_retained_memory_bytes {
            return Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                required,
                limit: self.maximum_retained_memory_bytes,
            });
        }
        Ok(())
    }

    fn prepare_history_for_peak(
        &mut self,
        scene_peak_bytes: u64,
        incoming_history_bytes: u64,
        incoming_history_count: usize,
    ) -> Result<(), CoreError> {
        loop {
            let history_bytes = self
                .history
                .retained_bytes
                .checked_add(incoming_history_bytes)
                .ok_or_else(scene_memory_overflow)?;
            let total = scene_peak_bytes
                .checked_add(history_bytes)
                .ok_or_else(scene_memory_overflow)?;
            let count = self
                .history
                .entry_count()
                .checked_add(incoming_history_count)
                .ok_or_else(scene_item_count_overflow)?;
            if count <= self.history.limit && total <= self.maximum_retained_memory_bytes {
                return Ok(());
            }
            if !self.history.evict_oldest()? {
                return Err(CoreError::ResourceLimit {
                    resource: "retained_scene_memory_bytes",
                    required: total,
                    limit: self.maximum_retained_memory_bytes,
                });
            }
        }
    }

    fn prune_selection(&mut self) {
        self.selection
            .region_ids
            .retain(|id| self.capture_regions.iter().any(|region| region.id == *id));
        self.selection
            .object_ids
            .retain(|id| self.scene_objects.iter().any(|object| object.id == *id));
    }

    fn normalize_scene_storage(&mut self) {
        normalize_vec_capacity(&mut self.capture_regions);
        normalize_vec_capacity(&mut self.scene_objects);
    }
}

impl EditCommand {
    /// Checked logical retained size of this command, including all nested
    /// vectors, strings, resolved font names, and stroke samples.
    pub fn retained_memory_bytes(&self) -> Result<u64, CoreError> {
        let mut bytes = type_bytes::<Self>()?;
        match self {
            Self::DeleteRegions(items) => checked_add_memory(
                &mut bytes,
                allocation_bytes::<IndexedRegion>(items.capacity())?,
            )?,
            Self::TransformRegions(transforms) => checked_add_memory(
                &mut bytes,
                allocation_bytes::<RegionTransform>(transforms.capacity())?,
            )?,
            Self::AddObject(item) | Self::AllocateStep { object: item, .. } => {
                checked_add_memory(&mut bytes, item.object.payload.retained_heap_bytes()?)?;
            }
            Self::AddObjects(items) | Self::DeleteObjects(items) => {
                checked_add_memory(
                    &mut bytes,
                    allocation_bytes::<IndexedObject>(items.capacity())?,
                )?;
                for item in items {
                    checked_add_memory(&mut bytes, item.object.payload.retained_heap_bytes()?)?;
                }
            }
            Self::DeleteObjectsAndCompactSteps {
                objects, relabels, ..
            } => {
                checked_add_memory(
                    &mut bytes,
                    allocation_bytes::<IndexedObject>(objects.capacity())?,
                )?;
                for item in objects {
                    checked_add_memory(&mut bytes, item.object.payload.retained_heap_bytes()?)?;
                }
                checked_add_memory(
                    &mut bytes,
                    allocation_bytes::<StepRelabel>(relabels.capacity())?,
                )?;
            }
            Self::TransformObjects(transforms) => checked_add_memory(
                &mut bytes,
                allocation_bytes::<ObjectTransform>(transforms.capacity())?,
            )?,
            Self::ReplaceObjectPayload { before, after, .. }
            | Self::EditText { before, after, .. } => {
                checked_add_memory(&mut bytes, before.retained_heap_bytes()?)?;
                checked_add_memory(&mut bytes, after.retained_heap_bytes()?)?;
            }
            Self::ReorderObjects { before, after } => {
                checked_add_memory(&mut bytes, allocation_bytes::<ObjectId>(before.capacity())?)?;
                checked_add_memory(&mut bytes, allocation_bytes::<ObjectId>(after.capacity())?)?;
            }
            Self::AddRegion(_) | Self::ReorderObject { .. } => {}
        }
        Ok(bytes)
    }

    fn validate_apply(&self, document: &EditorDocument) -> Result<(), CoreError> {
        match self {
            Self::AddRegion(item) => validate_region_insertion(document, item),
            Self::DeleteRegions(items) => validate_regions_present(document, items),
            Self::TransformRegions(transforms) => {
                validate_nonempty_unique_region_transforms(transforms)?;
                for transform in transforms {
                    if document.region(transform.id)?.rect != transform.before {
                        return Err(CoreError::InvalidCommand(
                            "region transform before-state does not match",
                        ));
                    }
                    validate_region_rect(transform.after, "transformed region must be non-empty")?;
                }
                Ok(())
            }
            Self::AddObject(item) => validate_object_insertion(document, item),
            Self::AddObjects(items) => validate_object_restoration(document, items),
            Self::DeleteObjects(items) => validate_objects_present(document, items),
            Self::DeleteObjectsAndCompactSteps {
                objects,
                relabels,
                before_next,
                ..
            } => {
                validate_objects_present(document, objects)?;
                if document.step_counters != *before_next {
                    return Err(CoreError::InvalidCommand(
                        "step counter changed before compacting deletion",
                    ));
                }
                validate_step_relabels(document, relabels, false)
            }
            Self::TransformObjects(transforms) => {
                validate_nonempty_unique_object_transforms(transforms)?;
                for transform in transforms {
                    if document.object(transform.id)?.transform != transform.before {
                        return Err(CoreError::InvalidCommand(
                            "object transform before-state does not match",
                        ));
                    }
                    transform.after.validate()?.inverse()?;
                }
                Ok(())
            }
            Self::ReplaceObjectPayload { id, before, after } => {
                let object = document.object(*id)?;
                if &object.payload != before {
                    return Err(CoreError::InvalidCommand(
                        "replacement before-payload does not match",
                    ));
                }
                after.validate(document.maximum_text_bytes)?;
                if object.kind() != after.kind() {
                    return Err(CoreError::WrongObjectKind);
                }
                Ok(())
            }
            Self::EditText {
                id,
                before,
                after,
                before_bounds,
                after_bounds,
                before_transform,
                after_transform,
            } => validate_text_edit(
                document,
                *id,
                (before, *before_bounds, *before_transform),
                (after, *after_bounds, *after_transform),
            ),
            Self::ReorderObject { id, before, after } => {
                validate_reorder(document, *id, *before, *after)
            }
            Self::ReorderObjects { before, after } => {
                validate_object_order(document, before, after)
            }
            Self::AllocateStep {
                object,
                before_next,
                after_next,
            } => {
                let SceneObjectPayload::Step(step) = &object.object.payload else {
                    return Err(CoreError::InvalidCommand("expected a step object"));
                };
                let mut expected = *before_next;
                let counter = expected
                    .get_mut(usize::from(step.profile))
                    .ok_or(CoreError::InvalidCommand("invalid step profile"))?;
                let label = *counter;
                *counter = counter.checked_add(1).ok_or(CoreError::StepOverflow)?;
                if document.step_counters != *before_next
                    || step.label != label
                    || expected != *after_next
                {
                    return Err(CoreError::InvalidCommand(
                        "step allocation state does not match",
                    ));
                }
                validate_object_insertion(document, object)
            }
        }
    }

    fn validate_revert(&self, document: &EditorDocument) -> Result<(), CoreError> {
        match self {
            Self::AddRegion(item) => validate_region_at_index(document, item),
            Self::DeleteRegions(items) => validate_region_restoration(document, items),
            Self::TransformRegions(transforms) => {
                validate_nonempty_unique_region_transforms(transforms)?;
                for transform in transforms {
                    if document.region(transform.id)?.rect != transform.after {
                        return Err(CoreError::InvalidCommand(
                            "region transform after-state does not match",
                        ));
                    }
                    validate_region_rect(transform.before, "original region must be non-empty")?;
                }
                Ok(())
            }
            Self::AddObject(item) => validate_object_at_index(document, item),
            Self::AddObjects(items) => validate_objects_present(document, items),
            Self::DeleteObjects(items) => validate_object_restoration(document, items),
            Self::DeleteObjectsAndCompactSteps {
                objects,
                relabels,
                after_next,
                ..
            } => {
                validate_object_restoration(document, objects)?;
                if document.step_counters != *after_next {
                    return Err(CoreError::InvalidCommand(
                        "step counter changed before restoring compacted deletion",
                    ));
                }
                validate_step_relabels(document, relabels, true)
            }
            Self::TransformObjects(transforms) => {
                validate_nonempty_unique_object_transforms(transforms)?;
                for transform in transforms {
                    if document.object(transform.id)?.transform != transform.after {
                        return Err(CoreError::InvalidCommand(
                            "object transform after-state does not match",
                        ));
                    }
                    transform.before.validate()?.inverse()?;
                }
                Ok(())
            }
            Self::ReplaceObjectPayload { id, before, after } => {
                let object = document.object(*id)?;
                if &object.payload != after {
                    return Err(CoreError::InvalidCommand(
                        "replacement after-payload does not match",
                    ));
                }
                before.validate(document.maximum_text_bytes)?;
                if object.kind() != before.kind() {
                    return Err(CoreError::WrongObjectKind);
                }
                Ok(())
            }
            Self::EditText {
                id,
                before,
                after,
                before_bounds,
                after_bounds,
                before_transform,
                after_transform,
            } => validate_text_edit(
                document,
                *id,
                (after, *after_bounds, *after_transform),
                (before, *before_bounds, *before_transform),
            ),
            Self::ReorderObject { id, before, after } => {
                validate_reorder(document, *id, *after, *before)
            }
            Self::ReorderObjects { before, after } => {
                validate_object_order(document, after, before)
            }
            Self::AllocateStep {
                object,
                before_next: _,
                after_next,
            } => {
                if document.step_counters != *after_next {
                    return Err(CoreError::InvalidCommand(
                        "step allocator changed before undo",
                    ));
                }
                validate_object_at_index(document, object)
            }
        }
    }

    fn scene_memory_after_apply(
        &self,
        document: &EditorDocument,
        before: u64,
    ) -> Result<u64, CoreError> {
        match self {
            Self::AddRegion(_) => add_memory(before, type_bytes::<CaptureRegion>()?),
            Self::DeleteRegions(items) => {
                subtract_memory(before, allocation_bytes::<CaptureRegion>(items.len())?)
            }
            Self::TransformRegions(_)
            | Self::TransformObjects(_)
            | Self::ReorderObject { .. }
            | Self::ReorderObjects { .. } => Ok(before),
            Self::AddObject(item) | Self::AllocateStep { object: item, .. } => {
                add_memory(before, item.object.retained_memory_bytes()?)
            }
            Self::AddObjects(items) => add_memory(before, indexed_objects_retained_bytes(items)?),
            Self::DeleteObjects(items) => {
                subtract_memory(before, present_objects_retained_bytes(document, items)?)
            }
            Self::DeleteObjectsAndCompactSteps { objects, .. } => {
                subtract_memory(before, present_objects_retained_bytes(document, objects)?)
            }
            Self::ReplaceObjectPayload { id, after, .. } | Self::EditText { id, after, .. } => {
                let current = document.object(*id)?.retained_memory_bytes()?;
                let replacement = retained_object_bytes_with_payload(after)?;
                add_memory(subtract_memory(before, current)?, replacement)
            }
        }
    }

    fn scene_memory_after_revert(
        &self,
        document: &EditorDocument,
        before: u64,
    ) -> Result<u64, CoreError> {
        match self {
            Self::AddRegion(_) => subtract_memory(before, type_bytes::<CaptureRegion>()?),
            Self::DeleteRegions(items) => {
                add_memory(before, allocation_bytes::<CaptureRegion>(items.len())?)
            }
            Self::TransformRegions(_)
            | Self::TransformObjects(_)
            | Self::ReorderObject { .. }
            | Self::ReorderObjects { .. } => Ok(before),
            Self::AddObject(item) | Self::AllocateStep { object: item, .. } => subtract_memory(
                before,
                document.object(item.object.id)?.retained_memory_bytes()?,
            ),
            Self::AddObjects(items) => {
                subtract_memory(before, present_objects_retained_bytes(document, items)?)
            }
            Self::DeleteObjects(items) => {
                add_memory(before, indexed_objects_retained_bytes(items)?)
            }
            Self::DeleteObjectsAndCompactSteps { objects, .. } => {
                add_memory(before, indexed_objects_retained_bytes(objects)?)
            }
            Self::ReplaceObjectPayload {
                id,
                before: original,
                ..
            }
            | Self::EditText {
                id,
                before: original,
                ..
            } => {
                let current = document.object(*id)?.retained_memory_bytes()?;
                let replacement = retained_object_bytes_with_payload(original)?;
                add_memory(subtract_memory(before, current)?, replacement)
            }
        }
    }

    fn apply_validated(&self, document: &mut EditorDocument) {
        match self {
            Self::AddRegion(item) => {
                document
                    .capture_regions
                    .insert(item.index, item.region.clone());
            }
            Self::DeleteRegions(items) => {
                for item in items.iter().rev() {
                    document.capture_regions.remove(item.index);
                }
            }
            Self::TransformRegions(transforms) => {
                for transform in transforms {
                    let region = document
                        .capture_regions
                        .iter_mut()
                        .find(|region| region.id == transform.id);
                    debug_assert!(region.is_some());
                    if let Some(region) = region {
                        region.rect = transform.after;
                    }
                }
            }
            Self::AddObject(item) => {
                document
                    .scene_objects
                    .insert(item.index, item.object.clone());
            }
            Self::AddObjects(items) => {
                for item in items {
                    document
                        .scene_objects
                        .insert(item.index, item.object.clone());
                }
            }
            Self::DeleteObjects(items) => {
                for item in items.iter().rev() {
                    document.scene_objects.remove(item.index);
                }
            }
            Self::DeleteObjectsAndCompactSteps {
                objects,
                relabels,
                after_next,
                ..
            } => {
                for item in objects.iter().rev() {
                    document.scene_objects.remove(item.index);
                }
                apply_step_relabels(&mut document.scene_objects, relabels, true);
                document.step_counters = *after_next;
            }
            Self::TransformObjects(transforms) => {
                for transform in transforms {
                    let object = document
                        .scene_objects
                        .iter_mut()
                        .find(|object| object.id == transform.id);
                    debug_assert!(object.is_some());
                    if let Some(object) = object {
                        object.transform = transform.after;
                    }
                }
            }
            Self::ReplaceObjectPayload { id, after, .. } => {
                let object = document
                    .scene_objects
                    .iter_mut()
                    .find(|object| object.id == *id);
                debug_assert!(object.is_some());
                if let Some(object) = object {
                    object.payload = after.clone();
                }
            }
            Self::EditText {
                id,
                after,
                after_bounds,
                after_transform,
                ..
            } => {
                let object = document
                    .scene_objects
                    .iter_mut()
                    .find(|object| object.id == *id);
                debug_assert!(object.is_some());
                if let Some(object) = object {
                    object.payload = after.clone();
                    object.local_bounds = *after_bounds;
                    object.transform = *after_transform;
                }
            }
            Self::ReorderObject { id, after, .. } => move_object_validated(document, *id, *after),
            Self::ReorderObjects { after, .. } => {
                apply_object_order_validated(&mut document.scene_objects, after);
            }
            Self::AllocateStep {
                object, after_next, ..
            } => {
                document
                    .scene_objects
                    .insert(object.index, object.object.clone());
                document.step_counters = *after_next;
            }
        }
        document.normalize_scene_storage();
    }

    fn revert_validated(&self, document: &mut EditorDocument) {
        match self {
            Self::AddRegion(item) => {
                document.capture_regions.remove(item.index);
            }
            Self::DeleteRegions(items) => {
                for item in items {
                    document
                        .capture_regions
                        .insert(item.index, item.region.clone());
                }
            }
            Self::TransformRegions(transforms) => {
                for transform in transforms {
                    let region = document
                        .capture_regions
                        .iter_mut()
                        .find(|region| region.id == transform.id);
                    debug_assert!(region.is_some());
                    if let Some(region) = region {
                        region.rect = transform.before;
                    }
                }
            }
            Self::AddObject(item) => {
                document.scene_objects.remove(item.index);
            }
            Self::AddObjects(items) => {
                for item in items.iter().rev() {
                    document.scene_objects.remove(item.index);
                }
            }
            Self::DeleteObjects(items) => {
                for item in items {
                    document
                        .scene_objects
                        .insert(item.index, item.object.clone());
                }
            }
            Self::DeleteObjectsAndCompactSteps {
                objects,
                relabels,
                before_next,
                ..
            } => {
                for item in objects {
                    document
                        .scene_objects
                        .insert(item.index, item.object.clone());
                }
                apply_step_relabels(&mut document.scene_objects, relabels, false);
                document.step_counters = *before_next;
            }
            Self::TransformObjects(transforms) => {
                for transform in transforms {
                    let object = document
                        .scene_objects
                        .iter_mut()
                        .find(|object| object.id == transform.id);
                    debug_assert!(object.is_some());
                    if let Some(object) = object {
                        object.transform = transform.before;
                    }
                }
            }
            Self::ReplaceObjectPayload { id, before, .. } => {
                let object = document
                    .scene_objects
                    .iter_mut()
                    .find(|object| object.id == *id);
                debug_assert!(object.is_some());
                if let Some(object) = object {
                    object.payload = before.clone();
                }
            }
            Self::EditText {
                id,
                before,
                before_bounds,
                before_transform,
                ..
            } => {
                let object = document
                    .scene_objects
                    .iter_mut()
                    .find(|object| object.id == *id);
                debug_assert!(object.is_some());
                if let Some(object) = object {
                    object.payload = before.clone();
                    object.local_bounds = *before_bounds;
                    object.transform = *before_transform;
                }
            }
            Self::ReorderObject { id, before, .. } => {
                move_object_validated(document, *id, *before);
            }
            Self::ReorderObjects { before, .. } => {
                apply_object_order_validated(&mut document.scene_objects, before);
            }
            Self::AllocateStep {
                object,
                before_next,
                ..
            } => {
                document.scene_objects.remove(object.index);
                document.step_counters = *before_next;
            }
        }
        document.normalize_scene_storage();
    }
}

fn normalize_vec_capacity<T>(values: &mut Vec<T>) {
    if values.capacity() == values.len() {
        return;
    }
    *values = mem::take(values).into_boxed_slice().into_vec();
}

fn validate_region_insertion(
    document: &EditorDocument,
    item: &IndexedRegion,
) -> Result<(), CoreError> {
    item.region.validate()?;
    if item.index > document.capture_regions.len() {
        return Err(CoreError::InvalidCommand(
            "region insertion index is out of bounds",
        ));
    }
    if document
        .capture_regions
        .iter()
        .any(|region| region.id == item.region.id)
    {
        return Err(CoreError::DuplicateId);
    }
    document.validate_new_regions(1)
}

fn validate_region_at_index(
    document: &EditorDocument,
    item: &IndexedRegion,
) -> Result<(), CoreError> {
    if document.capture_regions.get(item.index) == Some(&item.region) {
        Ok(())
    } else {
        Err(CoreError::InvalidCommand(
            "region command state does not match its retained index",
        ))
    }
}

fn validate_regions_present(
    document: &EditorDocument,
    items: &[IndexedRegion],
) -> Result<(), CoreError> {
    validate_nonempty_strictly_increasing_indices(
        items.iter().map(|item| item.index),
        "region deletion must retain unique sorted indices",
    )?;
    for item in items {
        validate_region_at_index(document, item)?;
    }
    Ok(())
}

fn validate_region_restoration(
    document: &EditorDocument,
    items: &[IndexedRegion],
) -> Result<(), CoreError> {
    validate_nonempty_strictly_increasing_indices(
        items.iter().map(|item| item.index),
        "region restoration must retain unique sorted indices",
    )?;
    document.validate_new_regions(items.len())?;
    for (offset, item) in items.iter().enumerate() {
        item.region.validate()?;
        let available = document
            .capture_regions
            .len()
            .checked_add(offset)
            .ok_or_else(scene_item_count_overflow)?;
        if item.index > available {
            return Err(CoreError::InvalidCommand(
                "restored region index is out of bounds",
            ));
        }
        if document
            .capture_regions
            .iter()
            .any(|region| region.id == item.region.id)
        {
            return Err(CoreError::DuplicateId);
        }
    }
    Ok(())
}

fn validate_object_insertion(
    document: &EditorDocument,
    item: &IndexedObject,
) -> Result<(), CoreError> {
    if item.index > document.scene_objects.len() {
        return Err(CoreError::InvalidCommand(
            "object insertion index is out of bounds",
        ));
    }
    if document
        .scene_objects
        .iter()
        .any(|object| object.id == item.object.id)
    {
        return Err(CoreError::DuplicateId);
    }
    document.validate_new_object(&item.object)
}

fn validate_object_at_index(
    document: &EditorDocument,
    item: &IndexedObject,
) -> Result<(), CoreError> {
    if document.scene_objects.get(item.index) == Some(&item.object) {
        Ok(())
    } else {
        Err(CoreError::InvalidCommand(
            "object command state does not match its retained index",
        ))
    }
}

fn validate_objects_present(
    document: &EditorDocument,
    items: &[IndexedObject],
) -> Result<(), CoreError> {
    validate_nonempty_strictly_increasing_indices(
        items.iter().map(|item| item.index),
        "object deletion must retain unique sorted indices",
    )?;
    for item in items {
        validate_object_at_index(document, item)?;
    }
    Ok(())
}

fn validate_object_restoration(
    document: &EditorDocument,
    items: &[IndexedObject],
) -> Result<(), CoreError> {
    validate_nonempty_strictly_increasing_indices(
        items.iter().map(|item| item.index),
        "object restoration must retain unique sorted indices",
    )?;
    document.validate_new_objects(items.len())?;
    for (offset, item) in items.iter().enumerate() {
        item.object.validate(document.maximum_text_bytes)?;
        let available = document
            .scene_objects
            .len()
            .checked_add(offset)
            .ok_or_else(scene_item_count_overflow)?;
        if item.index > available {
            return Err(CoreError::InvalidCommand(
                "restored object index is out of bounds",
            ));
        }
        if document
            .scene_objects
            .iter()
            .any(|object| object.id == item.object.id)
            || items[..offset]
                .iter()
                .any(|prior| prior.object.id == item.object.id)
        {
            return Err(CoreError::DuplicateId);
        }
    }
    Ok(())
}

fn validate_step_relabels(
    document: &EditorDocument,
    relabels: &[StepRelabel],
    use_after: bool,
) -> Result<(), CoreError> {
    for (index, relabel) in relabels.iter().enumerate() {
        if relabels[..index].iter().any(|prior| prior.id == relabel.id) {
            return Err(CoreError::InvalidCommand(
                "step compaction contains a duplicate object",
            ));
        }
        let object = document.object(relabel.id)?;
        let SceneObjectPayload::Step(step) = &object.payload else {
            return Err(CoreError::WrongObjectKind);
        };
        let expected = if use_after {
            relabel.after
        } else {
            relabel.before
        };
        if step.label != expected {
            return Err(CoreError::InvalidCommand(
                "step label changed before compacting deletion",
            ));
        }
    }
    Ok(())
}

fn apply_step_relabels(objects: &mut [SceneObject], relabels: &[StepRelabel], use_after: bool) {
    for relabel in relabels {
        let object = objects.iter_mut().find(|object| object.id == relabel.id);
        debug_assert!(object.is_some());
        if let Some(SceneObject {
            payload: SceneObjectPayload::Step(step),
            ..
        }) = object
        {
            step.label = if use_after {
                relabel.after
            } else {
                relabel.before
            };
        }
    }
}

fn validate_nonempty_strictly_increasing_indices(
    indices: impl IntoIterator<Item = usize>,
    message: &'static str,
) -> Result<(), CoreError> {
    let mut indices = indices.into_iter();
    let Some(mut previous) = indices.next() else {
        return Err(CoreError::InvalidCommand(message));
    };
    for index in indices {
        if index <= previous {
            return Err(CoreError::InvalidCommand(message));
        }
        previous = index;
    }
    Ok(())
}

fn validate_nonempty_unique_region_transforms(
    transforms: &[RegionTransform],
) -> Result<(), CoreError> {
    if transforms.is_empty()
        || transforms.iter().enumerate().any(|(index, transform)| {
            transforms[..index]
                .iter()
                .any(|previous| previous.id == transform.id)
        })
    {
        return Err(CoreError::InvalidCommand(
            "region transforms must contain unique identifiers",
        ));
    }
    Ok(())
}

fn validate_nonempty_unique_object_transforms(
    transforms: &[ObjectTransform],
) -> Result<(), CoreError> {
    if transforms.is_empty()
        || transforms.iter().enumerate().any(|(index, transform)| {
            transforms[..index]
                .iter()
                .any(|previous| previous.id == transform.id)
        })
    {
        return Err(CoreError::InvalidCommand(
            "object transforms must contain unique identifiers",
        ));
    }
    Ok(())
}

fn validate_region_rect(
    rect: Rect<GlobalLogical>,
    empty_message: &'static str,
) -> Result<(), CoreError> {
    rect.min.validate()?;
    rect.max.validate()?;
    if rect.is_empty() {
        Err(CoreError::InvalidGeometry(empty_message))
    } else {
        Ok(())
    }
}

fn validate_reorder(
    document: &EditorDocument,
    id: ObjectId,
    source: usize,
    target: usize,
) -> Result<(), CoreError> {
    if target >= document.scene_objects.len() {
        return Err(CoreError::InvalidCommand(
            "object reorder target is out of bounds",
        ));
    }
    if document.scene_objects.get(source).map(|object| object.id) != Some(id) {
        return Err(CoreError::InvalidCommand(
            "object reorder source state does not match",
        ));
    }
    Ok(())
}

fn validate_text_edit(
    document: &EditorDocument,
    id: ObjectId,
    source: (
        &SceneObjectPayload,
        Rect<Local>,
        Affine<Local, GlobalLogical>,
    ),
    target: (
        &SceneObjectPayload,
        Rect<Local>,
        Affine<Local, GlobalLogical>,
    ),
) -> Result<(), CoreError> {
    let (source, source_bounds, source_transform) = source;
    let (target, target_bounds, target_transform) = target;
    let object = document.object(id)?;
    if &object.payload != source
        || object.local_bounds != source_bounds
        || object.transform != source_transform
    {
        return Err(CoreError::InvalidCommand(
            "text edit source state does not match",
        ));
    }
    if !matches!(source, SceneObjectPayload::Text(_))
        || !matches!(target, SceneObjectPayload::Text(_))
    {
        return Err(CoreError::WrongObjectKind);
    }
    target.validate(document.maximum_text_bytes)?;
    validate_local_bounds(target_bounds)?;
    target_transform.validate()?.inverse()?;
    Ok(())
}

fn validate_local_bounds(bounds: Rect<Local>) -> Result<(), CoreError> {
    bounds.min.validate()?;
    bounds.max.validate()?;
    if bounds.is_empty() {
        return Err(CoreError::InvalidGeometry(
            "scene object bounds must be non-empty",
        ));
    }
    Ok(())
}

/// Conservative fontless text bounds used only when the shared shaping engine
/// is unavailable. Shaping-aware controllers should prefer their measured
/// width, height, and resolved face identities with
/// [`EditorDocument::edit_text_layout`].
pub fn fallback_text_bounds(
    text: &TextObject,
    before: Rect<Local>,
) -> Result<Rect<Local>, CoreError> {
    // Core deliberately has no font/shaping dependency. These upper-bound
    // metrics leave room for wide proportional glyphs and the renderer's
    // 9/7-em line height so retained bounds do not clip ordinary shaped text.
    let conservative_advance = text.font_size * 1.1;
    let conservative_line_height = text.font_size * 1.4;
    let fixed_width = text.wrap_width;
    let mut line_width = 0.0_f64;
    let mut maximum_line_width = 0.0_f64;
    let mut lines = 1_u32;
    for character in text.text.chars() {
        if character == '\n' {
            maximum_line_width = maximum_line_width.max(line_width);
            line_width = 0.0;
            lines = lines.saturating_add(1);
            continue;
        }
        if let Some(width) = fixed_width
            && line_width > 0.0
            && line_width + conservative_advance > width
        {
            maximum_line_width = maximum_line_width.max(line_width);
            line_width = 0.0;
            lines = lines.saturating_add(1);
        }
        line_width += conservative_advance;
    }
    maximum_line_width = maximum_line_width.max(line_width);
    let width = fixed_width
        .unwrap_or_else(|| (maximum_line_width + text.font_size * 0.5).max(text.font_size));
    let height = (f64::from(lines) * conservative_line_height + text.font_size * 0.5)
        .max(text.font_size * 1.5)
        .max(text.box_height.unwrap_or(0.));
    Rect::from_xywh(before.min.x, before.min.y, width, height)
}

fn validate_object_order(
    document: &EditorDocument,
    source: &[ObjectId],
    target: &[ObjectId],
) -> Result<(), CoreError> {
    let current = document
        .scene_objects
        .iter()
        .map(|object| object.id)
        .collect::<Vec<_>>();
    if current != source {
        return Err(CoreError::InvalidCommand(
            "object reorder source state does not match",
        ));
    }
    if target.len() != source.len()
        || target
            .iter()
            .enumerate()
            .any(|(index, id)| target[..index].contains(id))
        || source.iter().any(|id| !target.contains(id))
    {
        return Err(CoreError::InvalidCommand(
            "object reorder target is not a permutation of the scene",
        ));
    }
    Ok(())
}

fn apply_object_order_validated(objects: &mut [SceneObject], order: &[ObjectId]) {
    debug_assert_eq!(objects.len(), order.len());
    for target in 0..order.len() {
        let current = objects[target..]
            .iter()
            .position(|object| object.id == order[target])
            .map(|offset| target + offset);
        debug_assert!(current.is_some());
        if let Some(current) = current {
            objects[target..=current].rotate_right(1);
        }
    }
}

fn retained_object_bytes_with_payload(payload: &SceneObjectPayload) -> Result<u64, CoreError> {
    let mut bytes = type_bytes::<SceneObject>()?;
    checked_add_memory(&mut bytes, payload.retained_heap_bytes()?)?;
    Ok(bytes)
}

fn add_object_command_retained_memory_bytes(object: &SceneObject) -> Result<u64, CoreError> {
    let mut bytes = type_bytes::<EditCommand>()?;
    checked_add_memory(
        &mut bytes,
        normalized_text_payload_retained_heap_bytes(&object.payload)?,
    )?;
    Ok(bytes)
}

fn delete_one_object_command_retained_memory_bytes(object: &SceneObject) -> Result<u64, CoreError> {
    let mut bytes = type_bytes::<EditCommand>()?;
    checked_add_memory(&mut bytes, allocation_bytes::<IndexedObject>(1)?)?;
    checked_add_memory(&mut bytes, object.payload.retained_heap_bytes()?)?;
    Ok(bytes)
}

fn edit_text_command_retained_memory_bytes(
    before: &SceneObjectPayload,
    after: &SceneObjectPayload,
) -> Result<u64, CoreError> {
    let mut bytes = type_bytes::<EditCommand>()?;
    checked_add_memory(&mut bytes, before.retained_heap_bytes()?)?;
    checked_add_memory(
        &mut bytes,
        normalized_text_payload_retained_heap_bytes(after)?,
    )?;
    Ok(bytes)
}

fn replace_object_scene_bytes(
    scene_bytes: u64,
    current: &SceneObject,
    replacement: &SceneObject,
) -> Result<u64, CoreError> {
    add_memory(
        subtract_memory(scene_bytes, current.retained_memory_bytes()?)?,
        replacement.retained_memory_bytes()?,
    )
}

fn normalize_text_storage(text: &mut TextObject) {
    text.text = mem::take(&mut text.text).into_boxed_str().into_string();
    text.font_family = mem::take(&mut text.font_family)
        .into_boxed_str()
        .into_string();
    for face in &mut text.resolved_faces {
        *face = mem::take(face).into_boxed_str().into_string();
    }
    normalize_vec_capacity(&mut text.resolved_faces);
}

fn normalized_text_snapshot_retained_memory_bytes(object: &SceneObject) -> Result<u64, CoreError> {
    let mut bytes = type_bytes::<SceneObject>()?;
    checked_add_memory(
        &mut bytes,
        normalized_text_payload_retained_heap_bytes(&object.payload)?,
    )?;
    Ok(bytes)
}

fn normalized_text_payload_retained_heap_bytes(
    payload: &SceneObjectPayload,
) -> Result<u64, CoreError> {
    let SceneObjectPayload::Text(text) = payload else {
        return Err(CoreError::WrongObjectKind);
    };
    let mut bytes = 0;
    checked_add_memory(&mut bytes, allocation_bytes::<u8>(text.text.len())?)?;
    checked_add_memory(&mut bytes, allocation_bytes::<u8>(text.font_family.len())?)?;
    checked_add_memory(
        &mut bytes,
        allocation_bytes::<String>(text.resolved_faces.len())?,
    )?;
    for face in &text.resolved_faces {
        checked_add_memory(&mut bytes, allocation_bytes::<u8>(face.len())?)?;
    }
    Ok(bytes)
}

fn indexed_objects_retained_bytes(items: &[IndexedObject]) -> Result<u64, CoreError> {
    let mut bytes = 0;
    for item in items {
        checked_add_memory(&mut bytes, item.object.retained_memory_bytes()?)?;
    }
    Ok(bytes)
}

fn present_objects_retained_bytes(
    document: &EditorDocument,
    items: &[IndexedObject],
) -> Result<u64, CoreError> {
    let mut bytes = 0;
    for item in items {
        checked_add_memory(
            &mut bytes,
            document.object(item.object.id)?.retained_memory_bytes()?,
        )?;
    }
    Ok(bytes)
}

fn type_bytes<T>() -> Result<u64, CoreError> {
    u64::try_from(size_of::<T>()).map_err(|_| scene_memory_overflow())
}

fn allocation_bytes<T>(count: usize) -> Result<u64, CoreError> {
    let count = u64::try_from(count).map_err(|_| scene_memory_overflow())?;
    count
        .checked_mul(type_bytes::<T>()?)
        .ok_or_else(scene_memory_overflow)
}

fn checked_add_memory(total: &mut u64, additional: u64) -> Result<(), CoreError> {
    *total = total
        .checked_add(additional)
        .ok_or_else(scene_memory_overflow)?;
    Ok(())
}

fn add_memory(value: u64, additional: u64) -> Result<u64, CoreError> {
    value
        .checked_add(additional)
        .ok_or_else(scene_memory_overflow)
}

fn subtract_memory(value: u64, removed: u64) -> Result<u64, CoreError> {
    value
        .checked_sub(removed)
        .ok_or(CoreError::InvalidCommand("scene byte accounting underflow"))
}

fn scene_memory_overflow() -> CoreError {
    CoreError::ResourceLimit {
        resource: "retained_scene_memory_bytes",
        required: u64::MAX,
        limit: MAXIMUM_RETAINED_SCENE_MEMORY_BYTES,
    }
}

fn scene_item_count_overflow() -> CoreError {
    CoreError::ResourceLimit {
        resource: "scene_items",
        required: u64::MAX,
        limit: u64::MAX,
    }
}

fn move_object_validated(document: &mut EditorDocument, id: ObjectId, target: usize) {
    let source = document
        .scene_objects
        .iter()
        .position(|object| object.id == id);
    debug_assert!(source.is_some());
    if let Some(source) = source {
        let object = document.scene_objects.remove(source);
        document.scene_objects.insert(target, object);
    }
}

fn indexed_regions(
    regions: &[CaptureRegion],
    ids: &[RegionId],
) -> Result<Vec<IndexedRegion>, CoreError> {
    ids.iter()
        .map(|id| {
            let index = regions
                .iter()
                .position(|region| region.id == *id)
                .ok_or_else(|| CoreError::MissingRegion(id.to_string()))?;
            Ok(IndexedRegion {
                index,
                region: regions[index].clone(),
            })
        })
        .collect()
}

fn indexed_objects(
    objects: &[SceneObject],
    ids: &[ObjectId],
) -> Result<Vec<IndexedObject>, CoreError> {
    ids.iter()
        .map(|id| {
            let index = objects
                .iter()
                .position(|object| object.id == *id)
                .ok_or_else(|| CoreError::MissingObject(id.to_string()))?;
            Ok(IndexedObject {
                index,
                object: objects[index].clone(),
            })
        })
        .collect()
}

fn validate_samples(samples: &[StrokeSample]) -> Result<(), CoreError> {
    if samples.is_empty() {
        return Err(CoreError::InvalidGeometry(
            "retained stroke must contain a sample",
        ));
    }
    samples.iter().try_for_each(|sample| sample.validate())
}

fn validate_shape_style(style: &ShapeStyle) -> Result<(), CoreError> {
    if !style.sides.is_finite() || !(3.0..=32.0).contains(&style.sides) {
        return Err(CoreError::InvalidGeometry(
            "polygon sides must be between 3 and 32",
        ));
    }
    if style.stroke_width < 0.0 || !style.stroke_width.is_finite() {
        return Err(CoreError::InvalidGeometry(
            "shape stroke width must be finite and non-negative",
        ));
    }
    if style.corner_radius < 0.0 || !style.corner_radius.is_finite() {
        return Err(CoreError::InvalidGeometry(
            "corner radius must be finite and non-negative",
        ));
    }
    style.stroke_color.validate()?;
    style.fill_color.validate()?;
    Ok(())
}

fn finite(value: f64, name: &'static str) -> Result<(), CoreError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(CoreError::NonFiniteValue(name))
    }
}

fn positive_finite(value: f64, name: &'static str) -> Result<(), CoreError> {
    finite(value, name)?;
    if value > 0.0 {
        Ok(())
    } else {
        Err(CoreError::InvalidGeometry("value must be positive"))
    }
}

fn normalized(value: f64, name: &'static str) -> Result<(), CoreError> {
    finite(value, name)?;
    if (0.0..=1.0).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::InvalidGeometry(
            "normalized value must be between zero and one",
        ))
    }
}

fn nonnegative_finite(value: f64, name: &'static str) -> Result<(), CoreError> {
    if value.is_finite() && value >= 0. {
        Ok(())
    } else {
        Err(CoreError::InvalidGeometry(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    #[test]
    fn highlight_payloads_validate_strength_and_rounding() {
        for value in [
            serde_json::json!({"kind":"highlight","opacity":0.6,"corner_radius":16.0}),
            serde_json::json!({"kind":"blur-highlight","radius":12.0,"corner_radius":16.0}),
        ] {
            let payload: SceneObjectPayload = serde_json::from_value(value).unwrap();
            assert!(payload.validate(1024).is_ok());
        }
        for value in [
            serde_json::json!({"kind":"highlight","opacity":1.1,"corner_radius":16.0}),
            serde_json::json!({"kind":"highlight","opacity":0.6,"corner_radius":-1.0}),
            serde_json::json!({"kind":"blur-highlight","radius":0.0,"corner_radius":16.0}),
        ] {
            let payload: SceneObjectPayload = serde_json::from_value(value).unwrap();
            assert!(payload.validate(1024).is_err());
        }
    }

    fn document() -> EditorDocument {
        EditorDocument::new(1, 4, 100, 64)
    }

    fn unit_bounds() -> Rect<Local> {
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap()
    }

    fn identity() -> Affine<Local, GlobalLogical> {
        Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    }

    fn rectangle() -> SceneObject {
        SceneObject::new(
            identity(),
            unit_bounds(),
            SceneObjectPayload::Rectangle(ShapeStyle {
                shape: crate::config::ShapeKind::Rectangle,
                sides: 5.,
                stroke_color: Rgba::RED,
                stroke_width: 2.0,
                fill_color: Rgba {
                    alpha: 0.0,
                    ..Rgba::RED
                },
                corner_radius: 0.0,
            }),
        )
        .unwrap()
    }

    fn step_label(document: &EditorDocument, id: ObjectId) -> i64 {
        match &document.object(id).unwrap().payload {
            SceneObjectPayload::Step(step) => step.label,
            payload => panic!("expected Step, got {payload:?}"),
        }
    }

    fn text_object(text: String, font_family: String, resolved_faces: Vec<String>) -> SceneObject {
        SceneObject::new(
            identity(),
            unit_bounds(),
            SceneObjectPayload::Text(TextObject {
                vertical_alignment: crate::config::VerticalAlignment::Top,
                box_height: None,
                text,
                font_family,
                resolved_faces,
                font_size: 12.0,
                wrap_width: None,
                alignment: TextAlignment::Left,
                weight: TextWeight::Normal,
                color: Rgba::WHITE,
            }),
        )
        .unwrap()
    }

    fn pencil_with_samples(sample_count: usize) -> SceneObject {
        SceneObject::new(
            identity(),
            unit_bounds(),
            SceneObjectPayload::Pencil(PencilObject {
                samples: vec![
                    StrokeSample {
                        position: Point::new(1.0, 1.0),
                        pressure: 1.0,
                        opacity: 1.0,
                    };
                    sample_count
                ],
                width: 2.0,
                color: Rgba::RED,
                smoothing: 0.25,
                cap: CapStyle::Round,
            }),
        )
        .unwrap()
    }

    #[test]
    fn tool_taxonomy_covers_every_retained_kind() {
        let tools = [
            ToolKind::Pencil,
            ToolKind::Brush,
            ToolKind::Rectangle,
            ToolKind::Ellipse,
            ToolKind::Arrow,
            ToolKind::Step,
            ToolKind::Text,
            ToolKind::Blur,
            ToolKind::SmartCensor,
            ToolKind::Pixelate,
            ToolKind::StrongBlur,
            ToolKind::StrongPixelate,
            ToolKind::Eraser,
        ];
        assert!(tools.into_iter().all(ToolKind::creates_scene_object));
        assert!(!ToolKind::Region.creates_scene_object());
        assert!(!ToolKind::Pointer.creates_scene_object());
    }

    #[test]
    fn document_uses_configured_initial_tool() {
        let mut config = Config::default();
        config.editor.default_tool = DefaultTool::Arrow;
        let document = EditorDocument::from_config(&config).unwrap();
        assert_eq!(document.active_tool, ToolKind::Arrow);
    }

    #[test]
    fn selection_categories_are_mutually_exclusive_and_toggle() {
        let mut document = document();
        let region = document
            .add_region(Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap())
            .unwrap();
        let object = document.add_object(rectangle()).unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        document
            .selection
            .select_object(object, SelectionMode::Replace);
        assert!(document.selection.region_ids.is_empty());
        document
            .selection
            .select_object(object, SelectionMode::Toggle);
        assert!(document.selection.object_ids.is_empty());
    }

    #[test]
    fn region_and_object_transforms_are_exactly_undoable() {
        let mut document = document();
        let region = document
            .add_region(Rect::from_xywh(-10.0, 5.0, 10.0, 20.0).unwrap())
            .unwrap();
        let object = document.add_object(rectangle()).unwrap();
        let moved_region = Rect::from_xywh(100.0, 200.0, 30.0, 40.0).unwrap();
        let moved_object = Affine::new(2.0, 0.0, 0.0, 3.0, 7.0, 9.0);
        document.transform_region(region, moved_region).unwrap();
        document.transform_object(object, moved_object).unwrap();
        assert_eq!(document.object(object).unwrap().transform, moved_object);
        document.undo().unwrap();
        document.undo().unwrap();
        assert_ne!(document.region(region).unwrap().rect, moved_region);
        document.redo().unwrap();
        document.redo().unwrap();
        assert_eq!(document.region(region).unwrap().rect, moved_region);
        assert_eq!(document.object(object).unwrap().transform, moved_object);
    }

    #[test]
    fn profile_step_sequences_compact_independently_and_restore_across_history() {
        let mut document = EditorDocument::new(7, 100, 100, 64);
        let mut ids = Vec::new();
        for profile in [0, 1, 9] {
            document.set_active_profile(profile).unwrap();
            for expected in [7, 8, 9] {
                let (id, label) = document
                    .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
                    .unwrap();
                assert_eq!(label, expected);
                ids.push(id);
            }
        }
        // The latest allocation belongs to 9; undo it while 0 is active.
        document.set_active_profile(0).unwrap();
        document.undo().unwrap();
        assert_eq!(document.next_step_number(), 10);
        document.set_active_profile(9).unwrap();
        assert_eq!(document.next_step_number(), 9);
        document.set_active_profile(1).unwrap();
        document.redo().unwrap();
        assert_eq!(document.next_step_number(), 10);

        // Delete across sequences while an unrelated profile is active.
        document.set_active_profile(4).unwrap();
        document.delete_objects(&[ids[0], ids[4]]).unwrap();
        assert_eq!(document.next_step_number(), 7);
        assert_eq!(step_label(&document, ids[1]), 7);
        assert_eq!(step_label(&document, ids[2]), 8);
        assert_eq!(step_label(&document, ids[3]), 7);
        assert_eq!(step_label(&document, ids[5]), 8);
        assert_eq!(step_label(&document, ids[8]), 9);
        for (profile, expected) in [(0, 9), (1, 9), (9, 10)] {
            document.set_active_profile(profile).unwrap();
            assert_eq!(document.next_step_number(), expected);
        }
        document.undo().unwrap();
        assert_eq!(step_label(&document, ids[0]), 7);
        assert_eq!(step_label(&document, ids[4]), 8);
        document.set_active_profile(1).unwrap();
        assert_eq!(document.next_step_number(), 10);
        document.redo().unwrap();
        assert_eq!(document.next_step_number(), 9);
        document.delete_objects(&[ids[3], ids[5]]).unwrap();
        assert_eq!(document.next_step_number(), 7);
        document.set_active_profile(9).unwrap();
        assert_eq!(document.next_step_number(), 10);
        assert!(document.set_active_profile(10).is_err());
        assert_eq!(document.next_step_number(), 10);
    }

    #[test]
    fn deleting_a_step_compacts_labels_counter_and_undo_redo_exactly() {
        let mut document = document();
        let (first, first_label) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        let (second, second_label) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        let (third, third_label) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        assert_eq!((first_label, second_label, third_label), (1, 2, 3));
        assert_eq!(document.next_step_number(), 4);

        document.delete_objects(&[second]).unwrap();
        assert_eq!(step_label(&document, first), 1);
        assert_eq!(step_label(&document, third), 2);
        assert_eq!(document.next_step_number(), 3);

        document.undo().unwrap();
        assert_eq!(step_label(&document, first), 1);
        assert_eq!(step_label(&document, second), 2);
        assert_eq!(step_label(&document, third), 3);
        assert_eq!(document.next_step_number(), 4);

        document.redo().unwrap();
        assert!(document.object(second).is_err());
        assert_eq!(step_label(&document, third), 2);
        assert_eq!(document.next_step_number(), 3);

        document.undo().unwrap();
        document
            .add_region(Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap())
            .unwrap();
        assert_eq!(document.history_depth().1, 0, "new branch clears redo");
        let (_, next_label) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        assert_eq!(next_label, 4);
    }

    #[test]
    fn deleting_every_step_resets_the_counter_to_the_first_label() {
        let mut document = EditorDocument::new(7, 8, 100, 64);
        let (first, _) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        let (second, _) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();

        document.delete_objects(&[first, second]).unwrap();

        assert!(document.scene_objects.is_empty());
        assert_eq!(document.next_step_number(), 7);
        let (_, label) = document
            .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
            .unwrap();
        assert_eq!(label, 7);
    }

    #[test]
    fn bounded_history_drops_oldest_commands() {
        let mut document = EditorDocument::new(1, 2, 100, 64);
        for x in 0..3 {
            document
                .add_region(Rect::from_xywh(f64::from(x), 0.0, 1.0, 1.0).unwrap())
                .unwrap();
        }
        assert_eq!(document.history_depth(), (2, 0));
        document.undo().unwrap();
        document.undo().unwrap();
        assert_eq!(document.capture_regions.len(), 1);
        assert!(!document.undo().unwrap());
    }

    #[test]
    fn byte_pressure_evicts_the_farthest_redo_without_skipping_the_next_command() {
        let next = EditCommand::ReorderObject {
            id: ObjectId::new(),
            before: 2,
            after: 1,
        };
        let farthest = EditCommand::ReorderObject {
            id: ObjectId::new(),
            before: 1,
            after: 0,
        };
        let mut history = History::new(8);
        history
            .push_redo(HistoryEntry {
                command: farthest.clone(),
                retained_bytes: 11,
            })
            .unwrap();
        history
            .push_redo(HistoryEntry {
                command: next.clone(),
                retained_bytes: 13,
            })
            .unwrap();

        assert!(history.evict_oldest().unwrap());
        assert_eq!(history.retained_bytes, 13);
        assert_eq!(history.pop_redo().unwrap().unwrap().command, next);
        assert!(history.pop_redo().unwrap().is_none());
        assert_ne!(next, farthest);
    }

    #[test]
    fn capture_regions_are_bounded_and_rejection_is_atomic() {
        let mut document = EditorDocument::new(1, 10, 2, 64);
        document
            .add_region(Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap())
            .unwrap();
        document
            .add_region(Rect::from_xywh(2.0, 0.0, 1.0, 1.0).unwrap())
            .unwrap();
        let regions_before = document.capture_regions.clone();
        let history_before = document.history_depth();

        assert!(matches!(
            document.add_region(Rect::from_xywh(4.0, 0.0, 1.0, 1.0).unwrap()),
            Err(CoreError::ResourceLimit {
                resource: "capture_regions",
                required: 3,
                limit: 2,
            })
        ));
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);
    }

    #[test]
    fn outer_scene_capacity_is_charged_and_normalized_around_mutation() {
        let mut document = EditorDocument::new(1, 10, 100, 64);
        document.capture_regions.reserve_exact(31);
        document.scene_objects.reserve_exact(17);
        let expected = allocation_bytes::<CaptureRegion>(document.capture_regions.capacity())
            .unwrap()
            .checked_add(
                allocation_bytes::<SceneObject>(document.scene_objects.capacity()).unwrap(),
            )
            .unwrap();
        assert_eq!(document.scene_retained_memory_bytes().unwrap(), expected);

        document
            .add_region(Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap())
            .unwrap();
        assert_eq!(
            document.capture_regions.capacity(),
            document.capture_regions.len()
        );
        assert_eq!(
            document.scene_objects.capacity(),
            document.scene_objects.len()
        );

        let object = document.add_object(rectangle()).unwrap();
        assert_eq!(
            document.scene_objects.capacity(),
            document.scene_objects.len()
        );
        document.delete_objects(&[object]).unwrap();
        assert_eq!(
            document.scene_objects.capacity(),
            document.scene_objects.len()
        );
    }

    #[test]
    fn adversarial_freehand_and_text_metadata_are_charged_before_mutation() {
        let mut freehand = EditorDocument::new_with_retained_memory_limit(1, 10, 10, 64, 8 * 1_024);
        let history_before = freehand.history_depth();
        assert!(matches!(
            freehand.add_object(pencil_with_samples(1_024)),
            Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                ..
            })
        ));
        assert!(freehand.scene_objects.is_empty());
        assert_eq!(freehand.history_depth(), history_before);

        let mut text = EditorDocument::new_with_retained_memory_limit(1, 10, 10, 64, 8 * 1_024);
        let adversarial = text_object(
            "within-body-limit".to_owned(),
            "f".repeat(5_000),
            vec!["resolved-face".repeat(300)],
        );
        assert!(matches!(
            text.add_object(adversarial),
            Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                ..
            })
        ));
        assert!(text.scene_objects.is_empty());
        assert_eq!(text.history_depth(), (0, 0));
    }

    #[test]
    fn byte_bound_evicts_old_history_and_survives_undo_redo() {
        let initial = text_object("a".repeat(64), "sans".to_owned(), vec![]);
        let id = initial.id;
        let replacement = SceneObjectPayload::Text(TextObject {
            vertical_alignment: crate::config::VerticalAlignment::Top,
            box_height: None,
            text: "b".repeat(1_024),
            font_family: "sans".to_owned(),
            resolved_faces: vec![],
            font_size: 12.0,
            wrap_width: None,
            alignment: TextAlignment::Left,
            weight: TextWeight::Normal,
            color: Rgba::WHITE,
        });
        let add = EditCommand::AddObject(IndexedObject {
            index: 0,
            object: initial.clone(),
        });
        let replace = EditCommand::ReplaceObjectPayload {
            id,
            before: initial.payload.clone(),
            after: replacement.clone(),
        };
        let replacement_scene_bytes = retained_object_bytes_with_payload(&replacement).unwrap();
        let limit = initial
            .retained_memory_bytes()
            .unwrap()
            .max(replacement_scene_bytes)
            .checked_add(replace.retained_memory_bytes().unwrap())
            .unwrap()
            .max(
                initial
                    .retained_memory_bytes()
                    .unwrap()
                    .checked_add(add.retained_memory_bytes().unwrap())
                    .unwrap(),
            );
        let mut document = EditorDocument::new_with_retained_memory_limit(1, 10, 10, 2_048, limit);

        document.add_object(initial).unwrap();
        let aggregate_without_pre_eviction = replacement_scene_bytes
            .checked_add(document.history_retained_memory_bytes())
            .and_then(|bytes| bytes.checked_add(replace.retained_memory_bytes().unwrap()))
            .unwrap();
        assert!(aggregate_without_pre_eviction > limit);
        document
            .replace_object_payload(id, replacement.clone())
            .unwrap();
        assert_eq!(document.history_depth(), (1, 0));
        assert!(document.retained_memory_bytes().unwrap() <= limit);

        assert!(document.undo().unwrap());
        assert_eq!(document.history_depth(), (0, 1));
        assert!(document.retained_memory_bytes().unwrap() <= limit);
        assert!(document.redo().unwrap());
        assert_eq!(document.history_depth(), (1, 0));
        assert!(document.retained_memory_bytes().unwrap() <= limit);
    }

    #[test]
    fn undo_pre_evicts_unrelated_redo_before_restoring_a_large_scene() {
        let large = text_object("a".repeat(4_096), "sans".to_owned(), vec![]);
        let large_id = large.id;
        let add_large = EditCommand::AddObject(IndexedObject {
            index: 0,
            object: large.clone(),
        });
        let delete_large = EditCommand::DeleteObjects(
            indexed_objects(std::slice::from_ref(&large), &[large_id]).unwrap(),
        );
        let region = CaptureRegion::new(Rect::from_xywh(0.0, 0.0, 2.0, 2.0).unwrap()).unwrap();
        let add_region = EditCommand::AddRegion(IndexedRegion {
            index: 0,
            region: region.clone(),
        });
        let large_scene = large.retained_memory_bytes().unwrap();
        let region_scene = type_bytes::<CaptureRegion>().unwrap();
        let add_large_bytes = add_large.retained_memory_bytes().unwrap();
        let delete_large_bytes = delete_large.retained_memory_bytes().unwrap();
        let add_region_bytes = add_region.retained_memory_bytes().unwrap();
        let limit = large_scene
            .checked_add(add_large_bytes)
            .unwrap()
            .max(large_scene.checked_add(delete_large_bytes).unwrap())
            .max(
                region_scene
                    .checked_add(delete_large_bytes)
                    .and_then(|bytes| bytes.checked_add(add_region_bytes))
                    .unwrap(),
            );
        assert!(
            large_scene
                .checked_add(delete_large_bytes)
                .and_then(|bytes| bytes.checked_add(add_region_bytes))
                .unwrap()
                > limit
        );

        let mut document = EditorDocument::new_with_retained_memory_limit(1, 10, 10, 8_192, limit);
        document.add_object(large).unwrap();
        document.delete_objects(&[large_id]).unwrap();
        document.add_region(region.rect).unwrap();
        assert_eq!(document.history_depth(), (2, 0));

        assert!(document.undo().unwrap());
        assert_eq!(document.history_depth(), (1, 1));
        assert!(document.undo().unwrap());
        assert!(document.object(large_id).is_ok());
        assert_eq!(document.history_depth(), (0, 1));
        assert!(document.retained_memory_bytes().unwrap() <= limit);
    }

    #[test]
    fn render_snapshot_omits_history_and_selection_bookkeeping() {
        let mut document = document();
        let region = document
            .add_region(Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap())
            .unwrap();
        let object = document.add_object(rectangle()).unwrap();
        document
            .selection
            .select_object(object, SelectionMode::Replace);
        let original_history = document.history_depth();
        let original_history_bytes = document.history_retained_memory_bytes();

        let snapshot = document.render_snapshot();
        assert_eq!(snapshot.session_id, document.session_id);
        assert_eq!(snapshot.capture_regions, document.capture_regions);
        assert_eq!(snapshot.scene_objects, document.scene_objects);
        assert_eq!(snapshot.history_depth(), (0, 0));
        assert_eq!(snapshot.history_retained_memory_bytes(), 0);
        assert_eq!(snapshot.selection, Selection::default());
        assert_eq!(document.history_depth(), original_history);
        assert_eq!(
            document.history_retained_memory_bytes(),
            original_history_bytes
        );
        assert_eq!(document.selection.object_ids, vec![object]);
        assert!(document.region(region).is_ok());

        let consumed = document.into_render_snapshot();
        assert_eq!(consumed.history_depth(), (0, 0));
        assert_eq!(consumed.selection, Selection::default());
    }

    #[test]
    fn deleted_selection_is_pruned_and_undo_restores_order() {
        let mut document = document();
        let first = document.add_object(rectangle()).unwrap();
        let second = document.add_object(rectangle()).unwrap();
        document
            .selection
            .select_object(first, SelectionMode::Replace);
        document.delete_objects(&[first]).unwrap();
        assert!(document.selection.object_ids.is_empty());
        document.undo().unwrap();
        assert_eq!(document.scene_objects[0].id, first);
        assert_eq!(document.scene_objects[1].id, second);
    }

    #[test]
    fn text_limit_and_object_limit_fail_without_mutation() {
        let mut document = EditorDocument::new(1, 10, 1, 4);
        document.add_object(rectangle()).unwrap();
        assert_eq!(
            document.add_object(rectangle()).unwrap_err().code(),
            ErrorCode::ResourceLimit
        );
        assert_eq!(document.scene_objects.len(), 1);

        let mut text_document = EditorDocument::new(1, 10, 2, 4);
        let text = SceneObject::new(
            identity(),
            unit_bounds(),
            SceneObjectPayload::Text(TextObject {
                vertical_alignment: crate::config::VerticalAlignment::Top,
                box_height: None,
                text: "12345".to_owned(),
                font_family: "sans".to_owned(),
                resolved_faces: vec![],
                font_size: 12.0,
                wrap_width: None,
                alignment: TextAlignment::Left,
                weight: TextWeight::Normal,
                color: Rgba::WHITE,
            }),
        )
        .unwrap();
        assert_eq!(
            text_document.add_object(text).unwrap_err().code(),
            ErrorCode::ResourceLimit
        );
        assert!(text_document.scene_objects.is_empty());
    }

    #[test]
    fn direct_text_sessions_coalesce_drafts_and_keep_reentry_distinct() {
        let mut document = EditorDocument::new(1, 8, 10, 4_096);
        let id = document
            .add_object(text_object(
                TEXT_PLACEHOLDER_FOR_TEST.to_owned(),
                "sans".to_owned(),
                Vec::new(),
            ))
            .unwrap();
        let creation_depth = document.history_depth();
        let session = document.begin_new_text_edit_session(id).unwrap();

        let SceneObjectPayload::Text(mut draft) = document.object(id).unwrap().payload.clone()
        else {
            unreachable!();
        };
        draft.text = "first draft".to_owned();
        draft.resolved_faces = vec!["DraftFace".to_owned()];
        let draft_bounds = Rect::from_xywh(0.0, 0.0, 44.0, 21.0).unwrap();
        document
            .update_text_edit_session(&session, draft, draft_bounds)
            .unwrap();
        assert_eq!(document.history_depth(), creation_depth);

        let SceneObjectPayload::Text(mut final_text) = document.object(id).unwrap().payload.clone()
        else {
            unreachable!();
        };
        final_text.text = "final shaped text".to_owned();
        final_text.resolved_faces = vec!["PinnedFace-Regular".to_owned()];
        let final_bounds = Rect::from_xywh(0.0, 0.0, 83.25, 42.5).unwrap();
        document
            .update_text_edit_session(&session, final_text, final_bounds)
            .unwrap();
        assert_eq!(document.history_depth(), creation_depth);
        assert_eq!(
            document.finish_text_edit_session(&session, false).unwrap(),
            TextEditOutcome::Committed
        );
        assert_eq!(document.history_depth(), creation_depth);
        let first_final = document.object(id).unwrap().clone();

        assert!(document.undo().unwrap());
        assert!(document.object(id).is_err());
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap(), &first_final);

        let unchanged_depth = document.history_depth();
        let unchanged = document.begin_text_edit_session(id).unwrap();
        assert_eq!(
            document
                .finish_text_edit_session(&unchanged, false)
                .unwrap(),
            TextEditOutcome::Unchanged
        );
        assert_eq!(document.history_depth(), unchanged_depth);

        let second = document.begin_text_edit_session(id).unwrap();
        let SceneObjectPayload::Text(mut second_text) =
            document.object(id).unwrap().payload.clone()
        else {
            unreachable!();
        };
        second_text.text.push('!');
        second_text.resolved_faces = vec!["PinnedFace-Bold".to_owned()];
        let second_bounds = Rect::from_xywh(0.0, 0.0, 91.0, 43.0).unwrap();
        document
            .update_text_edit_session(&second, second_text, second_bounds)
            .unwrap();
        assert_eq!(
            document.finish_text_edit_session(&second, false).unwrap(),
            TextEditOutcome::Committed
        );
        assert_eq!(document.history_depth().0, unchanged_depth.0 + 1);
        let second_final = document.object(id).unwrap().clone();

        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &first_final);
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap(), &second_final);
    }

    #[test]
    fn pristine_new_text_discard_collapses_its_creation_history() {
        let mut document = EditorDocument::new(1, 8, 10, 4_096);
        let region = document
            .add_region(Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap())
            .unwrap();
        let id = document
            .add_object(text_object(
                TEXT_PLACEHOLDER_FOR_TEST.to_owned(),
                "sans".to_owned(),
                Vec::new(),
            ))
            .unwrap();
        assert_eq!(document.history_depth(), (2, 0));
        let session = document.begin_new_text_edit_session(id).unwrap();

        assert_eq!(
            document.finish_text_edit_session(&session, true).unwrap(),
            TextEditOutcome::Discarded
        );
        assert!(document.scene_objects.is_empty());
        assert_eq!(document.history_depth(), (1, 0));
        assert!(document.undo().unwrap());
        assert!(document.region(region).is_err());
        assert!(!document.undo().unwrap());
    }

    #[test]
    fn empty_existing_text_discard_is_one_exact_delete_command() {
        let mut document = EditorDocument::new(1, 8, 10, 4_096);
        let id = document
            .add_object(text_object(
                "original".to_owned(),
                "sans".to_owned(),
                vec!["OriginalFace".to_owned()],
            ))
            .unwrap();
        let original = document.object(id).unwrap().clone();
        let history_before = document.history_depth().0;
        let session = document.begin_text_edit_session(id).unwrap();
        let SceneObjectPayload::Text(mut empty) = original.payload.clone() else {
            unreachable!();
        };
        empty.text.clear();
        empty.resolved_faces = vec!["EmptyFace".to_owned()];
        let empty_bounds = Rect::from_xywh(0.0, 0.0, 12.0, 18.0).unwrap();
        document
            .update_text_edit_session(&session, empty, empty_bounds)
            .unwrap();
        assert_eq!(document.history_depth().0, history_before);

        assert_eq!(
            document.finish_text_edit_session(&session, true).unwrap(),
            TextEditOutcome::Discarded
        );
        assert!(document.object(id).is_err());
        assert_eq!(document.history_depth().0, history_before + 1);
        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &original);
        assert!(document.redo().unwrap());
        assert!(document.object(id).is_err());
    }

    #[test]
    fn text_session_snapshot_is_preflighted_and_charged_atomically() {
        let mut document = EditorDocument::new_with_retained_memory_limit(
            1,
            8,
            10,
            4_096,
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES,
        );
        let id = document
            .add_object(text_object(
                "opening text".repeat(32),
                "sans".to_owned(),
                vec!["OpeningFace".to_owned()],
            ))
            .unwrap();
        let object_before = document.object(id).unwrap().clone();
        let history_before = document.history_depth();
        let retained_before = document.retained_memory_bytes().unwrap();
        let snapshot_bytes =
            normalized_text_snapshot_retained_memory_bytes(document.object(id).unwrap()).unwrap();
        let required = retained_before.checked_add(snapshot_bytes).unwrap();

        document.maximum_retained_memory_bytes = required - 1;
        assert!(matches!(
            document.begin_text_edit_session(id),
            Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                required: rejected,
                limit,
            }) if rejected == required && limit == required - 1
        ));
        assert!(document.active_text_edit.is_none());
        assert_eq!(document.object(id).unwrap(), &object_before);
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(document.retained_memory_bytes().unwrap(), retained_before);

        document.maximum_retained_memory_bytes = required;
        let session = document.begin_text_edit_session(id).unwrap();
        assert_eq!(
            document.active_text_edit.as_ref().unwrap().retained_bytes,
            snapshot_bytes
        );
        assert_eq!(document.retained_memory_bytes().unwrap(), required);

        document.cancel_text_edit_session(&session).unwrap();
        assert!(document.active_text_edit.is_none());
        assert_eq!(document.object(id).unwrap(), &object_before);
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(document.retained_memory_bytes().unwrap(), retained_before);
    }

    #[test]
    fn text_session_snapshot_accounting_tracks_drafts_and_releases_on_close() {
        let mut document = EditorDocument::new(1, 8, 10, 8_192);
        let id = document
            .add_object(text_object(
                "original".to_owned(),
                "sans".to_owned(),
                vec!["OriginalFace".to_owned()],
            ))
            .unwrap();
        let original = document.object(id).unwrap().clone();
        let baseline = document.retained_memory_bytes().unwrap();

        let cancelled = document.begin_text_edit_session(id).unwrap();
        let snapshot_bytes = document.active_text_edit.as_ref().unwrap().retained_bytes;
        let SceneObjectPayload::Text(mut growing) = original.payload.clone() else {
            unreachable!();
        };
        growing.text = "expanded draft".repeat(64);
        growing.resolved_faces = vec!["ExpandedFace".to_owned()];
        document
            .update_text_edit_session(
                &cancelled,
                growing,
                Rect::from_xywh(0.0, 0.0, 512.0, 48.0).unwrap(),
            )
            .unwrap();
        assert_eq!(
            document.retained_memory_bytes().unwrap(),
            document
                .scene_retained_memory_bytes()
                .unwrap()
                .checked_add(document.history_retained_memory_bytes())
                .and_then(|bytes| bytes.checked_add(snapshot_bytes))
                .unwrap()
        );
        document.cancel_text_edit_session(&cancelled).unwrap();
        assert!(document.active_text_edit.is_none());
        assert_eq!(document.object(id).unwrap(), &original);
        assert_eq!(document.retained_memory_bytes().unwrap(), baseline);

        let committed = document.begin_text_edit_session(id).unwrap();
        let SceneObjectPayload::Text(mut shrinking) = original.payload.clone() else {
            unreachable!();
        };
        shrinking.text = "x".to_owned();
        shrinking.resolved_faces = vec!["SmallFace".to_owned()];
        let final_bounds = Rect::from_xywh(0.0, 0.0, 12.0, 20.0).unwrap();
        document
            .update_text_edit_session(&committed, shrinking, final_bounds)
            .unwrap();
        document
            .finish_text_edit_session(&committed, false)
            .unwrap();
        assert!(document.active_text_edit.is_none());
        assert_eq!(
            document.retained_memory_bytes().unwrap(),
            document
                .scene_retained_memory_bytes()
                .unwrap()
                .checked_add(document.history_retained_memory_bytes())
                .unwrap()
        );
        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &original);
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap().local_bounds, final_bounds);
    }

    #[test]
    fn growing_draft_rejection_is_atomic_and_a_later_shrink_commits() {
        let mut document = EditorDocument::new_with_retained_memory_limit(
            1,
            8,
            10,
            8_192,
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES,
        );
        let id = document
            .add_object(text_object(
                "moderate text".to_owned(),
                "sans".to_owned(),
                Vec::new(),
            ))
            .unwrap();
        let session = document.begin_text_edit_session(id).unwrap();
        let before = document.object(id).unwrap().clone();
        let history_before = document.history_depth();
        document.maximum_retained_memory_bytes = document
            .retained_memory_bytes()
            .unwrap()
            .checked_add(1_024)
            .unwrap();

        let SceneObjectPayload::Text(mut growing) = before.payload.clone() else {
            unreachable!();
        };
        growing.text = "x".repeat(6_000);
        let growing_bounds = Rect::from_xywh(0.0, 0.0, 6_000.0, 20.0).unwrap();
        assert!(matches!(
            document.update_text_edit_session(&session, growing, growing_bounds),
            Err(CoreError::ResourceLimit {
                resource: "retained_scene_memory_bytes",
                ..
            })
        ));
        assert_eq!(document.object(id).unwrap(), &before);
        assert_eq!(document.history_depth(), history_before);

        let SceneObjectPayload::Text(mut shrinking) = before.payload.clone() else {
            unreachable!();
        };
        shrinking.text = "x".to_owned();
        shrinking.resolved_faces = vec!["SmallFace".to_owned()];
        let shrinking_bounds = Rect::from_xywh(0.0, 0.0, 12.0, 20.0).unwrap();
        document
            .update_text_edit_session(&session, shrinking, shrinking_bounds)
            .unwrap();
        assert_eq!(document.history_depth(), history_before);
        document.finish_text_edit_session(&session, false).unwrap();
        assert_eq!(document.history_depth().0, history_before.0 + 1);
    }

    #[test]
    fn new_text_commit_evicts_only_older_history_and_protects_active_add() {
        let mut document = EditorDocument::new_with_retained_memory_limit(
            1,
            8,
            10,
            4_096,
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES,
        );
        let region = document
            .add_region(Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap())
            .unwrap();
        let id = document
            .add_object(text_object(
                TEXT_PLACEHOLDER_FOR_TEST.to_owned(),
                "sans".to_owned(),
                Vec::new(),
            ))
            .unwrap();
        let session = document.begin_new_text_edit_session(id).unwrap();
        let active_history = document.history_depth();
        assert!(matches!(
            document.delete_objects(&[id]),
            Err(CoreError::InvalidCommand(
                "semantic mutation is disabled during a text edit session"
            ))
        ));
        assert_eq!(document.history_depth(), active_history);
        assert!(document.object(id).is_ok());

        let SceneObjectPayload::Text(mut final_text) = document.object(id).unwrap().payload.clone()
        else {
            unreachable!();
        };
        final_text.text = "final".repeat(128);
        final_text.resolved_faces = vec!["PinnedFace-Regular".repeat(8)];
        normalize_text_storage(&mut final_text);
        let final_bounds = Rect::from_xywh(0.0, 0.0, 640.0, 24.0).unwrap();
        let mut final_object = document.object(id).unwrap().clone();
        final_object.payload = SceneObjectPayload::Text(final_text.clone());
        final_object.local_bounds = final_bounds;

        let candidate_scene = replace_object_scene_bytes(
            document.scene_retained_memory_bytes().unwrap(),
            document.object(id).unwrap(),
            &final_object,
        )
        .unwrap();
        let replacement_bytes = EditCommand::AddObject(IndexedObject {
            index: 0,
            object: final_object.clone(),
        })
        .retained_memory_bytes()
        .unwrap();
        let active_bytes = document.history.undo.back().unwrap().retained_bytes;
        let active_snapshot_bytes = document.active_text_edit.as_ref().unwrap().retained_bytes;
        let older_bytes = document
            .history
            .retained_bytes
            .checked_sub(active_bytes)
            .unwrap();
        let live_bytes = candidate_scene
            .checked_add(document.history.retained_bytes)
            .and_then(|bytes| bytes.checked_add(active_snapshot_bytes))
            .unwrap();
        let protected_only_bytes = candidate_scene.checked_add(replacement_bytes).unwrap();
        let unpruned_commit_bytes = protected_only_bytes.checked_add(older_bytes).unwrap();
        let limit = live_bytes.max(protected_only_bytes);
        assert!(unpruned_commit_bytes > limit);
        let unreleased_transition_bytes = protected_only_bytes
            .checked_add(active_bytes)
            .and_then(|bytes| bytes.checked_add(active_snapshot_bytes))
            .unwrap();
        assert!(unreleased_transition_bytes > limit);
        document.maximum_retained_memory_bytes = limit;

        document
            .update_text_edit_session(&session, final_text, final_bounds)
            .unwrap();
        assert_eq!(document.history_depth(), (2, 0));
        assert_eq!(
            document.finish_text_edit_session(&session, false).unwrap(),
            TextEditOutcome::Committed
        );
        assert_eq!(document.history_depth(), (1, 0));
        assert!(document.region(region).is_ok());
        assert_eq!(document.object(id).unwrap(), &final_object);
        assert!(document.retained_memory_bytes().unwrap() <= limit);

        assert!(document.undo().unwrap());
        assert!(document.object(id).is_err());
        assert!(document.region(region).is_ok());
        assert!(!document.undo().unwrap());
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap(), &final_object);
    }

    const TEXT_PLACEHOLDER_FOR_TEST: &str = "Text";

    #[test]
    fn resolved_text_layout_is_one_exact_undoable_command() {
        let mut document = EditorDocument::new(1, 8, 10, 4_096);
        let id = document
            .add_object(text_object("old".to_owned(), "sans".to_owned(), Vec::new()))
            .unwrap();
        let before = document.object(id).unwrap().clone();
        let history_before = document.history_depth().0;
        let SceneObjectPayload::Text(mut after) = before.payload.clone() else {
            unreachable!();
        };
        after.text = "shaped text".to_owned();
        after.resolved_faces = vec!["PinnedFace-Regular".to_owned()];
        let measured = Rect::from_xywh(0.0, 0.0, 73.25, 41.5).unwrap();

        document
            .edit_text_layout(id, after.clone(), measured)
            .unwrap();
        assert_eq!(document.history_depth().0, history_before + 1);
        assert_eq!(document.object(id).unwrap().local_bounds, measured);
        assert_eq!(
            document.object(id).unwrap().payload,
            SceneObjectPayload::Text(after.clone())
        );

        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &before);
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap().local_bounds, measured);
        assert_eq!(
            document.object(id).unwrap().payload,
            SceneObjectPayload::Text(after)
        );
    }

    #[test]
    fn text_edits_update_auto_and_fixed_bounds_with_exact_undo_redo() {
        let mut automatic = EditorDocument::new(1, 8, 10, 1_024);
        let object = automatic
            .add_object(text_object(String::new(), "sans".to_owned(), Vec::new()))
            .unwrap();
        let before_bounds = automatic.object(object).unwrap().local_bounds;
        let history_before = automatic.history_depth().0;

        automatic
            .edit_text(object, "WWWWWWWWWW".to_owned())
            .unwrap();
        let after_bounds = automatic.object(object).unwrap().local_bounds;
        assert!(after_bounds.width() >= 10.0 * 12.0);
        assert!(after_bounds.height() > before_bounds.height());
        assert_eq!(automatic.history_depth().0, history_before + 1);

        assert!(automatic.undo().unwrap());
        assert_eq!(
            automatic.object(object).unwrap().local_bounds,
            before_bounds
        );
        assert!(matches!(
            &automatic.object(object).unwrap().payload,
            SceneObjectPayload::Text(text) if text.text.is_empty()
        ));
        assert!(automatic.redo().unwrap());
        assert_eq!(automatic.object(object).unwrap().local_bounds, after_bounds);
        assert!(matches!(
            &automatic.object(object).unwrap().payload,
            SceneObjectPayload::Text(text) if text.text == "WWWWWWWWWW"
        ));

        let fixed_object = SceneObject::new(
            identity(),
            Rect::from_xywh(0.0, 0.0, 24.0, 18.0).unwrap(),
            SceneObjectPayload::Text(TextObject {
                vertical_alignment: crate::config::VerticalAlignment::Top,
                box_height: None,
                text: String::new(),
                font_family: "sans".to_owned(),
                resolved_faces: Vec::new(),
                font_size: 12.0,
                wrap_width: Some(24.0),
                alignment: TextAlignment::Left,
                weight: TextWeight::Normal,
                color: Rgba::WHITE,
            }),
        )
        .unwrap();
        let mut fixed = EditorDocument::new(1, 8, 10, 1_024);
        let fixed_id = fixed.add_object(fixed_object).unwrap();
        fixed.edit_text(fixed_id, "WWWWWWWWWW".to_owned()).unwrap();
        let fixed_bounds = fixed.object(fixed_id).unwrap().local_bounds;
        assert!((fixed_bounds.width() - 24.0).abs() < f64::EPSILON);
        assert!(fixed_bounds.height() >= 10.0 * 12.0);
        assert_eq!(fixed.object(fixed_id).unwrap().transform, identity());
    }

    #[test]
    fn step_overflow_is_fail_closed() {
        let mut document = EditorDocument::new(i64::MAX, 2, 5, 10);
        assert_eq!(
            document
                .allocate_step(identity(), unit_bounds(), Rgba::RED, Rgba::WHITE)
                .unwrap_err()
                .code(),
            ErrorCode::StepOverflow
        );
        assert!(document.scene_objects.is_empty());
    }

    #[test]
    fn invalid_multi_edit_is_atomic() {
        let mut document = document();
        let first = document
            .add_region(Rect::from_xywh(0.0, 0.0, 2.0, 2.0).unwrap())
            .unwrap();
        let original = document.capture_regions.clone();
        let error = document
            .execute(EditCommand::TransformRegions(vec![
                RegionTransform {
                    id: first,
                    before: original[0].rect,
                    after: Rect::from_xywh(4.0, 4.0, 2.0, 2.0).unwrap(),
                },
                RegionTransform {
                    id: RegionId::new(),
                    before: original[0].rect,
                    after: Rect::from_xywh(8.0, 8.0, 2.0, 2.0).unwrap(),
                },
            ]))
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::MissingRegion);
        assert_eq!(document.capture_regions, original);
    }

    #[test]
    fn selected_group_moves_to_front_or_back_in_one_undoable_command() {
        for direction in [ZOrderDirection::Front, ZOrderDirection::Back] {
            let mut document = EditorDocument::new(1, 16, 100, 64);
            let ids: Vec<_> = (0..5)
                .map(|_| document.add_object(rectangle()).unwrap())
                .collect();
            document
                .selection
                .select_object(ids[1], SelectionMode::Replace);
            document.selection.select_object(ids[3], SelectionMode::Add);
            let before = document.history_depth().0;
            assert!(document.reorder_selected_objects(direction).unwrap());
            let expected = if direction == ZOrderDirection::Front {
                vec![ids[0], ids[2], ids[4], ids[1], ids[3]]
            } else {
                vec![ids[1], ids[3], ids[0], ids[2], ids[4]]
            };
            assert_eq!(
                document
                    .scene_objects
                    .iter()
                    .map(|o| o.id)
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(document.history_depth().0, before + 1);
            assert!(!document.reorder_selected_objects(direction).unwrap());
            document.undo().unwrap();
            assert_eq!(
                document
                    .scene_objects
                    .iter()
                    .map(|o| o.id)
                    .collect::<Vec<_>>(),
                ids
            );
        }
    }

    #[test]
    fn selected_group_moves_one_z_step_with_stable_order_and_one_history_entry() {
        let mut document = EditorDocument::new(1, 16, 100, 64);
        let first = document.add_object(rectangle()).unwrap();
        let second = document.add_object(rectangle()).unwrap();
        let third = document.add_object(rectangle()).unwrap();
        let fourth = document.add_object(rectangle()).unwrap();
        document
            .selection
            .select_object(first, SelectionMode::Replace);
        document.selection.select_object(third, SelectionMode::Add);
        let history_before = document.history_depth().0;

        assert!(
            document
                .reorder_selected_objects(ZOrderDirection::Forward)
                .unwrap()
        );
        assert_eq!(
            document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            vec![second, first, fourth, third]
        );
        assert_eq!(document.selection.object_ids, vec![first, third]);
        assert_eq!(document.history_depth().0, history_before + 1);

        assert!(document.undo().unwrap());
        assert_eq!(
            document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            vec![first, second, third, fourth]
        );
        assert!(document.redo().unwrap());
        assert_eq!(
            document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            vec![second, first, fourth, third]
        );

        assert!(
            document
                .reorder_selected_objects(ZOrderDirection::Backward)
                .unwrap()
        );
        assert_eq!(
            document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            vec![first, second, third, fourth]
        );
    }
}
