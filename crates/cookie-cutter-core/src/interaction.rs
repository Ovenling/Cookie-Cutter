//! Compositor-independent retained editor interaction.
//!
//! Pointer motion never mutates [`EditorDocument`]. A gesture retains its
//! press-time snapshot and exposes a transient preview; release submits one
//! semantic [`EditCommand`], while abort simply drops the preview and restores
//! the press-time selection.

use crate::{
    Affine, Config, CoreError, GlobalLogical, Local, Point, Rect,
    scene::{
        EditCommand, EditorDocument, ObjectId, ObjectTransform, RegionId, RegionTransform,
        SceneObject, SceneObjectKind, SceneObjectPayload, Selection, SelectionMode, ToolKind,
    },
    step::StepGeometry,
};

const NORMAL_NUDGE: f64 = 1.0;
const ACCELERATED_NUDGE: f64 = 10.0;
const VERY_ACCELERATED_NUDGE: f64 = 100.0;
const MINIMUM_OBJECT_SIZE: f64 = 1.0;
const DRAG_THRESHOLD: f64 = 4.0;
const DRAG_THRESHOLD_SQUARED: f64 = DRAG_THRESHOLD * DRAG_THRESHOLD;

/// Logical-pixel interaction dimensions copied from the capture configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InteractionConfig {
    pub handle_size: f64,
    pub hit_slop: f64,
    pub minimum_region_size: f64,
}

impl InteractionConfig {
    pub fn new(
        handle_size: f64,
        hit_slop: f64,
        minimum_region_size: f64,
    ) -> Result<Self, CoreError> {
        if !handle_size.is_finite() || handle_size <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "interaction handle size must be positive and finite",
            ));
        }
        if !hit_slop.is_finite() || hit_slop < 0.0 {
            return Err(CoreError::InvalidGeometry(
                "interaction hit slop must be non-negative and finite",
            ));
        }
        if !minimum_region_size.is_finite() || minimum_region_size <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "minimum region size must be positive and finite",
            ));
        }
        Ok(Self {
            handle_size,
            hit_slop,
            minimum_region_size,
        })
    }

    pub fn from_config(config: &Config) -> Result<Self, CoreError> {
        config.validate()?;
        Self::new(
            config.editor.handle_size,
            config.editor.hit_slop,
            config.editor.minimum_region_size,
        )
    }
}

/// Modifier state attached to one pointer or keyboard event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InteractionModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

impl InteractionModifiers {
    fn selection_mode(self) -> SelectionMode {
        if self.control {
            SelectionMode::Toggle
        } else if self.shift {
            SelectionMode::Add
        } else {
            SelectionMode::Replace
        }
    }
}

/// The eight generic axis-aligned selection handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    NorthWest,
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
}

impl ResizeHandle {
    const ALL: [Self; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];

    const fn horizontal(self) -> Edge {
        match self {
            Self::NorthWest | Self::SouthWest | Self::West => Edge::Minimum,
            Self::NorthEast | Self::SouthEast | Self::East => Edge::Maximum,
            Self::North | Self::South => Edge::None,
        }
    }

    const fn vertical(self) -> Edge {
        match self {
            Self::NorthWest | Self::NorthEast | Self::North => Edge::Minimum,
            Self::SouthWest | Self::SouthEast | Self::South => Edge::Maximum,
            Self::East | Self::West => Edge::None,
        }
    }

    fn position(self, bounds: Rect<GlobalLogical>) -> Point<GlobalLogical> {
        let center_x = (bounds.min.x + bounds.max.x) * 0.5;
        let center_y = (bounds.min.y + bounds.max.y) * 0.5;
        match self {
            Self::NorthWest => bounds.min,
            Self::North => Point::new(center_x, bounds.min.y),
            Self::NorthEast => Point::new(bounds.max.x, bounds.min.y),
            Self::East => Point::new(bounds.max.x, center_y),
            Self::SouthEast => bounds.max,
            Self::South => Point::new(center_x, bounds.max.y),
            Self::SouthWest => Point::new(bounds.min.x, bounds.max.y),
            Self::West => Point::new(bounds.min.x, center_y),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Minimum,
    Maximum,
    None,
}

/// Selection category associated with a handle hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectionKind {
    Regions,
    Objects,
}

/// Result of hit-testing in global logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    StepStartHandle(ObjectId),
    ResizeHandle {
        kind: SelectionKind,
        handle: ResizeHandle,
    },
    Object(ObjectId),
    RotationHandle,
    Region(RegionId),
    Background,
}

/// Public gesture state used by presentation code to select editor chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionPhase {
    Ready,
    CreatingRegion,
    CreatingObject,
    SelectingObjects,
    MovingRegions,
    MovingObjects,
    RotatingObjects,
    ResizingRegions(ResizeHandle),
    ResizingObjects(ResizeHandle),
    DraggingStepStart,
}

/// Transient geometry. It is never part of document history or source pixels.
#[derive(Debug)]
pub enum InteractionPreview<'a> {
    CreatingRegion(Rect<GlobalLogical>),
    CreatingObject(&'a SceneObject),
    SelectingObjects(Rect<GlobalLogical>),
    TransformingRegions(&'a [RegionTransform]),
    TransformingObjects(&'a [ObjectTransform]),
    /// A single text object's fixed-width box is being reflowed. The preview
    /// owns payload and local-bounds changes instead of geometrically scaling
    /// glyphs.
    ReflowingText(&'a SceneObject),
    EditingStepStart(&'a SceneObject),
}

/// High-level result returned to an editor controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionResult {
    NoChange,
    SelectionChanged,
    GestureStarted(InteractionPhase),
    ObjectCreationRequested(ToolKind),
    GestureCommitted,
    GestureDiscarded,
    DocumentChanged,
    CancelCapture,
    FinalizeCopy,
    EnterDisabledNoRegions,
}

/// Keyboard inputs owned by the pure editor model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditorKey {
    Escape,
    Enter,
    Delete,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
}

#[derive(Debug, Clone)]
enum Gesture {
    DraggingStepStart {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        pointer_offset: ResizeDragOffset,
        prototype: Box<SceneObject>,
        preview: Box<SceneObject>,
        moved: bool,
    },
    CreatingRegion {
        selection_before: Selection,
        selection_mode: SelectionMode,
        anchor: Point<GlobalLogical>,
        preview: Rect<GlobalLogical>,
    },
    CreatingObject {
        selection_before: Selection,
        selection_mode: SelectionMode,
        anchor: Point<GlobalLogical>,
        prototype: Box<SceneObject>,
        preview: Box<SceneObject>,
        moved: bool,
    },
    SelectingObjects {
        selection_before: Selection,
        selection_mode: SelectionMode,
        anchor: Point<GlobalLogical>,
        preview: Rect<GlobalLogical>,
        click_region: Option<RegionId>,
        moved: bool,
    },
    MovingRegions {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        transforms: Vec<RegionTransform>,
    },
    MovingObjects {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        transforms: Vec<ObjectTransform>,
    },
    RotatingObjects {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        center: Point<GlobalLogical>,
        reference_angle: f64,
        transforms: Vec<ObjectTransform>,
    },
    ResizingRegions {
        selection_before: Selection,
        origin_handle: ResizeHandle,
        handle: ResizeHandle,
        pointer_offset: ResizeDragOffset,
        base_bounds: Rect<GlobalLogical>,
        minimum_width: f64,
        minimum_height: f64,
        transforms: Vec<RegionTransform>,
    },
    ResizingObjects {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        origin_handle: ResizeHandle,
        handle: ResizeHandle,
        pointer_offset: ResizeDragOffset,
        base_bounds: Rect<GlobalLogical>,
        minimum_width: f64,
        minimum_height: f64,
        transforms: Vec<ObjectTransform>,
        arrow_endpoint: Option<ArrowEndpointResize>,
        preserve_aspect: bool,
        alt_cycle: Option<ObjectId>,
        moved: bool,
    },
    ReflowingText {
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        origin_handle: ResizeHandle,
        handle: ResizeHandle,
        pointer_offset: ResizeDragOffset,
        base_bounds: Rect<GlobalLogical>,
        prototype: Box<SceneObject>,
        preview: Box<SceneObject>,
        alt_cycle: Option<ObjectId>,
        moved: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct ArrowEndpointResize {
    moving: Point<GlobalLogical>,
    fixed: Point<GlobalLogical>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ResizeDragOffset {
    x: f64,
    y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResizePress {
    alt_cycle: Option<ObjectId>,
    preserve_pointer_offset: bool,
}

impl ResizeDragOffset {
    const ZERO: Self = Self { x: 0.0, y: 0.0 };

    fn between(pointer: Point<GlobalLogical>, handle: Point<GlobalLogical>) -> Self {
        Self {
            x: handle.x - pointer.x,
            y: handle.y - pointer.y,
        }
    }

    fn apply(self, pointer: Point<GlobalLogical>) -> Result<Point<GlobalLogical>, CoreError> {
        let handle = Point::new(pointer.x + self.x, pointer.y + self.y);
        handle.validate()?;
        Ok(handle)
    }
}

impl Gesture {
    const fn phase(&self) -> InteractionPhase {
        match self {
            Self::DraggingStepStart { .. } => InteractionPhase::DraggingStepStart,
            Self::CreatingRegion { .. } => InteractionPhase::CreatingRegion,
            Self::CreatingObject { .. } => InteractionPhase::CreatingObject,
            Self::SelectingObjects { .. } => InteractionPhase::SelectingObjects,
            Self::MovingRegions { .. } => InteractionPhase::MovingRegions,
            Self::MovingObjects { .. } => InteractionPhase::MovingObjects,
            Self::RotatingObjects { .. } => InteractionPhase::RotatingObjects,
            Self::ResizingRegions { handle, .. } => InteractionPhase::ResizingRegions(*handle),
            Self::ResizingObjects { handle, .. } | Self::ReflowingText { handle, .. } => {
                InteractionPhase::ResizingObjects(*handle)
            }
        }
    }

    fn selection_before(&self) -> &Selection {
        match self {
            Self::DraggingStepStart {
                selection_before, ..
            }
            | Self::CreatingRegion {
                selection_before, ..
            }
            | Self::CreatingObject {
                selection_before, ..
            }
            | Self::SelectingObjects {
                selection_before, ..
            }
            | Self::MovingRegions {
                selection_before, ..
            }
            | Self::MovingObjects {
                selection_before, ..
            }
            | Self::RotatingObjects {
                selection_before, ..
            }
            | Self::ResizingRegions {
                selection_before, ..
            }
            | Self::ResizingObjects {
                selection_before, ..
            }
            | Self::ReflowingText {
                selection_before, ..
            } => selection_before,
        }
    }
}

/// Retained interaction state for one editor document.
#[derive(Debug, Clone)]
pub struct InteractionEngine {
    config: InteractionConfig,
    gesture: Option<Gesture>,
}

impl InteractionEngine {
    pub fn new(config: InteractionConfig) -> Result<Self, CoreError> {
        let config = InteractionConfig::new(
            config.handle_size,
            config.hit_slop,
            config.minimum_region_size,
        )?;
        Ok(Self {
            config,
            gesture: None,
        })
    }

    pub fn from_config(config: &Config) -> Result<Self, CoreError> {
        Self::new(InteractionConfig::from_config(config)?)
    }

    #[must_use]
    pub const fn config(&self) -> InteractionConfig {
        self.config
    }

    #[must_use]
    pub fn phase(&self) -> InteractionPhase {
        self.gesture
            .as_ref()
            .map_or(InteractionPhase::Ready, Gesture::phase)
    }

    #[must_use]
    pub fn preview(&self) -> Option<InteractionPreview<'_>> {
        match self.gesture.as_ref()? {
            Gesture::DraggingStepStart { preview, .. } => {
                Some(InteractionPreview::EditingStepStart(preview))
            }
            Gesture::CreatingRegion { preview, .. } => {
                Some(InteractionPreview::CreatingRegion(*preview))
            }
            Gesture::CreatingObject { preview, moved, .. }
                if *moved || !shape_creation_requires_drag(&preview.payload) =>
            {
                Some(InteractionPreview::CreatingObject(preview))
            }
            Gesture::CreatingObject { .. } => None,
            Gesture::SelectingObjects { preview, .. } => {
                Some(InteractionPreview::SelectingObjects(*preview))
            }
            Gesture::MovingRegions { transforms, .. }
            | Gesture::ResizingRegions { transforms, .. } => {
                Some(InteractionPreview::TransformingRegions(transforms))
            }
            Gesture::MovingObjects { transforms, .. }
            | Gesture::RotatingObjects { transforms, .. }
            | Gesture::ResizingObjects { transforms, .. } => {
                Some(InteractionPreview::TransformingObjects(transforms))
            }
            Gesture::ReflowingText { preview, .. } => {
                Some(InteractionPreview::ReflowingText(preview))
            }
        }
    }

    /// Applies the design hit order after toolbar controls have had a chance
    /// to consume the point: handles, selected objects, selected region edges,
    /// topmost objects, topmost regions, then background.
    pub fn hit_test(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<HitTarget, CoreError> {
        point.validate()?;
        if let Some(target) = self.hit_selection_handle(document, point) {
            return Ok(target);
        }

        for object in document
            .scene_objects
            .iter()
            .rev()
            .filter(|object| document.selection.object_ids.contains(&object.id))
        {
            if self.object_hit(object, point)? {
                return Ok(HitTarget::Object(object.id));
            }
        }

        for region in document
            .capture_regions
            .iter()
            .rev()
            .filter(|region| document.selection.region_ids.contains(&region.id))
        {
            if rect_edge_hit(region.rect, point, self.config.hit_slop) {
                return Ok(HitTarget::Region(region.id));
            }
        }

        for object in document.scene_objects.iter().rev() {
            if self.object_hit(object, point)? {
                return Ok(HitTarget::Object(object.id));
            }
        }

        for region in document.capture_regions.iter().rev() {
            if expanded_rect_contains(region.rect, point, self.config.hit_slop) {
                return Ok(HitTarget::Region(region.id));
            }
        }
        Ok(HitTarget::Background)
    }

    /// Hits only the already-selected annotations and their editing handles.
    /// Drawing tools use this without picking other objects or capture regions.
    fn selected_object_hit(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<HitTarget, CoreError> {
        point.validate()?;
        if document.selection.object_ids.is_empty() {
            return Ok(HitTarget::Background);
        }
        if let Some(target) = self.hit_selection_handle(document, point) {
            return Ok(target);
        }
        for object in document
            .scene_objects
            .iter()
            .rev()
            .filter(|object| document.selection.object_ids.contains(&object.id))
        {
            if self.object_hit(object, point)? {
                return Ok(HitTarget::Object(object.id));
            }
        }
        Ok(HitTarget::Background)
    }

    /// Region keeps editing its current selection without picking other regions.
    fn selected_region_hit(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> HitTarget {
        if document.selection.region_ids.is_empty() {
            return HitTarget::Background;
        }
        if let Some(
            target @ HitTarget::ResizeHandle {
                kind: SelectionKind::Regions,
                ..
            },
        ) = self.hit_selection_handle(document, point)
        {
            return target;
        }
        document
            .capture_regions
            .iter()
            .rev()
            .find(|region| {
                document.selection.region_ids.contains(&region.id)
                    && expanded_rect_contains(region.rect, point, self.config.hit_slop)
            })
            .map_or(HitTarget::Background, |region| HitTarget::Region(region.id))
    }

    /// Starts selection, movement, resize, or Region-tool creation.
    /// Annotation tools return [`InteractionResult::ObjectCreationRequested`]
    /// on eligible background so their tool controller can supply retained
    /// payload data through [`Self::begin_object_creation`].
    pub fn pointer_press(
        &mut self,
        document: &mut EditorDocument,
        point: Point<GlobalLogical>,
        modifiers: InteractionModifiers,
    ) -> Result<InteractionResult, CoreError> {
        point.validate()?;
        if self.gesture.is_some() {
            return Err(CoreError::InvalidCommand(
                "a pointer gesture is already active",
            ));
        }
        let selection_before = document.selection.clone();
        let hit = if document.active_tool == ToolKind::Pointer {
            self.hit_test(document, point)?
        } else if document.active_tool.creates_scene_object() {
            self.selected_object_hit(document, point)?
        } else if document.active_tool == ToolKind::Region {
            self.selected_region_hit(document, point)
        } else {
            HitTarget::Background
        };

        let alt_cycle = if document.active_tool == ToolKind::Pointer && modifiers.alt {
            self.next_object_cycle_target(document, point)?
        } else {
            None
        };

        if hit == HitTarget::RotationHandle {
            let objects =
                editable_selected_objects(&document.scene_objects, &document.selection.object_ids);
            let (corners, reference_angle) = rotation_geometry(&objects).ok_or(
                CoreError::InvalidCommand("rotation requires selected objects"),
            )?;
            let center = Point::new(
                corners[0].x.midpoint(corners[2].x),
                corners[0].y.midpoint(corners[2].y),
            );
            let transforms = objects
                .iter()
                .map(|object| ObjectTransform {
                    id: object.id,
                    before: object.transform,
                    after: object.transform,
                })
                .collect();
            self.gesture = Some(Gesture::RotatingObjects {
                selection_before,
                anchor: point,
                center,
                reference_angle,
                transforms,
            });
            return Ok(InteractionResult::GestureStarted(
                InteractionPhase::RotatingObjects,
            ));
        }

        if let HitTarget::ResizeHandle { kind, handle } = hit {
            return self.begin_resize(
                document,
                selection_before,
                point,
                kind,
                handle,
                ResizePress {
                    alt_cycle: if kind == SelectionKind::Objects {
                        alt_cycle
                    } else {
                        None
                    },
                    preserve_pointer_offset: false,
                },
            );
        }

        if let HitTarget::StepStartHandle(id) = hit {
            let prototype = Box::new(document.object(id)?.clone());
            let handle = self
                .step_start_handle(document)
                .ok_or(CoreError::WrongObjectKind)?;
            self.gesture = Some(Gesture::DraggingStepStart {
                selection_before,
                anchor: point,
                pointer_offset: ResizeDragOffset::between(point, handle),
                preview: prototype.clone(),
                prototype,
                moved: false,
            });
            return Ok(InteractionResult::GestureStarted(
                InteractionPhase::DraggingStepStart,
            ));
        }

        if let Some(target) = alt_cycle {
            document
                .selection
                .select_object(target, SelectionMode::Replace);
            return Ok(InteractionResult::SelectionChanged);
        }

        match hit {
            HitTarget::Object(id) => {
                let was_selected = document.selection.object_ids.contains(&id);
                let mode = modifiers.selection_mode();
                if !(mode == SelectionMode::Replace && was_selected) {
                    document.selection.select_object(id, mode);
                }
                if mode == SelectionMode::Toggle && was_selected {
                    return Ok(InteractionResult::SelectionChanged);
                }
                self.begin_move_objects(document, selection_before, point)
            }
            HitTarget::Region(id) => {
                if document.active_tool.creates_scene_object() {
                    return Ok(InteractionResult::ObjectCreationRequested(
                        document.active_tool,
                    ));
                }
                let was_selected = document.selection.region_ids.contains(&id);
                let mode = modifiers.selection_mode();
                if document.active_tool == ToolKind::Pointer && !was_selected {
                    if mode == SelectionMode::Replace {
                        document.selection.clear();
                    }
                    self.gesture = Some(Gesture::SelectingObjects {
                        selection_before,
                        selection_mode: mode,
                        anchor: point,
                        preview: Rect::from_min_max(point, point)?,
                        click_region: Some(id),
                        moved: false,
                    });
                    return Ok(InteractionResult::GestureStarted(
                        InteractionPhase::SelectingObjects,
                    ));
                }
                if !(mode == SelectionMode::Replace && was_selected) {
                    document.selection.select_region(id, mode);
                }
                if mode == SelectionMode::Toggle && was_selected {
                    return Ok(InteractionResult::SelectionChanged);
                }
                self.begin_move_regions(document, selection_before, point)
            }
            HitTarget::Background => match document.active_tool {
                ToolKind::Region => {
                    let mode = modifiers.selection_mode();
                    if mode == SelectionMode::Replace {
                        document.selection.clear();
                    }
                    let preview = Rect::from_min_max(point, point)?;
                    self.gesture = Some(Gesture::CreatingRegion {
                        selection_before,
                        selection_mode: mode,
                        anchor: point,
                        preview,
                    });
                    Ok(InteractionResult::GestureStarted(
                        InteractionPhase::CreatingRegion,
                    ))
                }
                ToolKind::Pointer => {
                    let mode = modifiers.selection_mode();
                    if mode == SelectionMode::Replace {
                        document.selection.clear();
                    }
                    self.gesture = Some(Gesture::SelectingObjects {
                        selection_before,
                        selection_mode: mode,
                        anchor: point,
                        preview: Rect::from_min_max(point, point)?,
                        click_region: None,
                        moved: false,
                    });
                    Ok(InteractionResult::GestureStarted(
                        InteractionPhase::SelectingObjects,
                    ))
                }
                tool if tool.creates_scene_object() => {
                    Ok(InteractionResult::ObjectCreationRequested(tool))
                }
                _ => Ok(InteractionResult::NoChange),
            },
            HitTarget::ResizeHandle { .. }
            | HitTarget::StepStartHandle(_)
            | HitTarget::RotationHandle => {
                unreachable!("handled above")
            }
        }
    }

    /// Starts a resize from anywhere inside the current selection.
    ///
    /// The closest of the eight side and corner handles is chosen, matching
    /// compositor-style right-button resizing without requiring a precise
    /// handle hit. The handle retains its press-time offset from the
    /// pointer, so later motion changes the size by exactly the pointer delta
    /// rather than snapping the handle to the press coordinate.
    pub fn pointer_resize_press(
        &mut self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<InteractionResult, CoreError> {
        point.validate()?;
        if self.gesture.is_some() {
            return Err(CoreError::InvalidCommand(
                "a pointer gesture is already active",
            ));
        }
        let (kind, bounds) = if let Some(bounds) = selected_object_bounds(document) {
            (SelectionKind::Objects, bounds)
        } else if let Some(bounds) = selected_region_bounds(document) {
            (SelectionKind::Regions, bounds)
        } else {
            return Ok(InteractionResult::NoChange);
        };
        if !expanded_rect_contains(bounds, point, self.config.hit_slop) {
            return Ok(InteractionResult::NoChange);
        }
        let mut handle = ResizeHandle::NorthWest;
        let mut handle_distance = squared_distance(point, handle.position(bounds));
        for candidate in ResizeHandle::ALL.into_iter().skip(1) {
            let candidate_distance = squared_distance(point, candidate.position(bounds));
            if candidate_distance < handle_distance {
                handle = candidate;
                handle_distance = candidate_distance;
            }
        }
        self.begin_resize(
            document,
            document.selection.clone(),
            point,
            kind,
            handle,
            ResizePress {
                alt_cycle: None,
                preserve_pointer_offset: true,
            },
        )
    }

    /// Begins a retained object creation gesture for the active annotation
    /// tool. Tool-specific controllers own payload construction; this engine
    /// owns global-logical drag geometry and the one-command commit boundary.
    pub fn begin_object_creation(
        &mut self,
        document: &mut EditorDocument,
        anchor: Point<GlobalLogical>,
        prototype: SceneObject,
        modifiers: InteractionModifiers,
    ) -> Result<InteractionResult, CoreError> {
        anchor.validate()?;
        if self.gesture.is_some() {
            return Err(CoreError::InvalidCommand(
                "a pointer gesture is already active",
            ));
        }
        if !tool_matches_object(document.active_tool, prototype.kind()) {
            return Err(CoreError::WrongObjectKind);
        }
        prototype.validate(usize::MAX)?;
        if document
            .scene_objects
            .iter()
            .any(|object| object.id == prototype.id)
        {
            return Err(CoreError::DuplicateId);
        }

        let selection_before = document.selection.clone();
        let selection_mode = modifiers.selection_mode();
        if selection_mode == SelectionMode::Replace {
            document.selection.clear();
        }
        let default_bounds = prototype.global_bounds();
        let initial_bounds = Rect::from_xywh(
            anchor.x,
            anchor.y,
            default_bounds.width().max(MINIMUM_OBJECT_SIZE),
            default_bounds.height().max(MINIMUM_OBJECT_SIZE),
        )?;
        let preview = match &prototype.payload {
            SceneObjectPayload::Arrow(_) => arrow_creation_object(&prototype, anchor, anchor)?,
            SceneObjectPayload::Step(_) => step_creation_object(&prototype, anchor)?,
            _ => object_with_creation_bounds(&prototype, initial_bounds)?,
        };
        self.gesture = Some(Gesture::CreatingObject {
            selection_before,
            selection_mode,
            anchor,
            prototype: Box::new(prototype),
            preview: Box::new(preview),
            moved: false,
        });
        Ok(InteractionResult::GestureStarted(
            InteractionPhase::CreatingObject,
        ))
    }

    /// Updates only transient preview geometry.
    pub fn pointer_motion(
        &mut self,
        point: Point<GlobalLogical>,
        modifiers: InteractionModifiers,
    ) -> Result<bool, CoreError> {
        point.validate()?;
        let Some(gesture) = self.gesture.as_mut() else {
            return Ok(false);
        };
        match gesture {
            Gesture::DraggingStepStart {
                anchor,
                pointer_offset,
                prototype,
                preview,
                moved,
                ..
            } => {
                *moved |= squared_distance(*anchor, point) > DRAG_THRESHOLD_SQUARED;
                if *moved {
                    let start = prototype
                        .transform
                        .inverse()?
                        .transform_point(pointer_offset.apply(point)?);
                    let SceneObjectPayload::Step(step) = &mut preview.payload else {
                        return Err(CoreError::WrongObjectKind);
                    };
                    step.start = Some(start.validate()?);
                    preview.validate(usize::MAX)?;
                }
            }
            Gesture::CreatingRegion {
                anchor, preview, ..
            } => {
                *preview = rect_from_points(*anchor, point)?;
            }
            Gesture::SelectingObjects {
                anchor,
                preview,
                moved,
                ..
            } => {
                *preview = rect_from_points(*anchor, point)?;
                *moved |= squared_distance(*anchor, point) > DRAG_THRESHOLD_SQUARED;
            }
            Gesture::CreatingObject {
                anchor,
                prototype,
                preview,
                moved,
                ..
            } => {
                let default = prototype.global_bounds();
                *moved |= squared_distance(*anchor, point) > DRAG_THRESHOLD_SQUARED;
                if matches!(&prototype.payload, SceneObjectPayload::Text(_)) {
                    **preview = text_creation_object(prototype, *anchor, point, *moved)?;
                } else if matches!(&prototype.payload, SceneObjectPayload::Arrow(_)) {
                    if *moved {
                        let endpoint = if modifiers.shift {
                            snap_line_endpoint_45(*anchor, point)?
                        } else {
                            point
                        };
                        **preview = arrow_creation_object(prototype, *anchor, endpoint)?;
                    }
                } else if matches!(&prototype.payload, SceneObjectPayload::Step(_)) {
                    **preview = step_creation_object(prototype, point)?;
                } else {
                    let bounds = if *moved {
                        creation_bounds(
                            *anchor,
                            point,
                            default.width() / default.height(),
                            modifiers,
                        )?
                    } else {
                        Rect::from_xywh(
                            anchor.x,
                            anchor.y,
                            default.width().max(MINIMUM_OBJECT_SIZE),
                            default.height().max(MINIMUM_OBJECT_SIZE),
                        )?
                    };
                    **preview = object_with_creation_bounds(prototype, bounds)?;
                }
            }
            Gesture::MovingRegions {
                anchor, transforms, ..
            } => {
                let dx = point.x - anchor.x;
                let dy = point.y - anchor.y;
                for transform in transforms {
                    transform.after = transform.before.translated(dx, dy)?;
                }
            }
            Gesture::MovingObjects {
                anchor, transforms, ..
            } => {
                let dx = point.x - anchor.x;
                let dy = point.y - anchor.y;
                for transform in transforms {
                    transform.after = translated_affine(transform.before, dx, dy)?;
                }
            }
            Gesture::RotatingObjects {
                anchor,
                center,
                reference_angle,
                transforms,
                ..
            } => {
                if squared_distance(*anchor, point) <= DRAG_THRESHOLD_SQUARED {
                    for transform in transforms {
                        transform.after = transform.before;
                    }
                    return Ok(true);
                }
                // The angle is undefined at the pivot. Keep the last preview
                // until the pointer has a direction again.
                if squared_distance(*center, point) <= f64::EPSILON {
                    return Ok(false);
                }
                let start = (anchor.y - center.y).atan2(anchor.x - center.x);
                let end = (point.y - center.y).atan2(point.x - center.x);
                let mut angle = end - start;
                if modifiers.shift {
                    let step = std::f64::consts::FRAC_PI_4;
                    angle = ((*reference_angle + angle) / step).round() * step - *reference_angle;
                }
                let (sin, cos) = angle.sin_cos();
                let mapping = Affine::new(
                    cos,
                    -sin,
                    sin,
                    cos,
                    center.x - cos.mul_add(center.x, -sin * center.y),
                    center.y - sin.mul_add(center.x, cos * center.y),
                );
                for transform in transforms {
                    transform.after =
                        if sin.abs() <= f64::EPSILON && (cos - 1.0).abs() <= f64::EPSILON {
                            transform.before
                        } else {
                            transform.before.then(mapping).validate()?
                        };
                }
            }
            Gesture::ResizingRegions {
                origin_handle,
                handle,
                pointer_offset,
                base_bounds,
                minimum_width,
                minimum_height,
                transforms,
                ..
            } => {
                let resize_point = pointer_offset.apply(point)?;
                *handle = effective_resize_handle(
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    modifiers.alt,
                );
                let after_bounds = resize_bounds(
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    *minimum_width,
                    *minimum_height,
                    modifiers,
                )?;
                let mapping = resize_mapping(*base_bounds, after_bounds, *origin_handle, *handle)?;
                for transform in transforms {
                    transform.after = mapping.transform_rect_bounds(transform.before);
                }
            }
            Gesture::ResizingObjects {
                anchor,
                origin_handle,
                handle,
                pointer_offset,
                base_bounds,
                minimum_width,
                minimum_height,
                transforms,
                arrow_endpoint,
                preserve_aspect,
                moved,
                ..
            } => {
                let beyond_threshold = squared_distance(*anchor, point) > DRAG_THRESHOLD_SQUARED;
                *moved |= beyond_threshold;
                if !beyond_threshold {
                    for transform in transforms {
                        transform.after = transform.before;
                    }
                    return Ok(true);
                }
                let resize_point = pointer_offset.apply(point)?;
                if let Some(endpoint) = arrow_endpoint {
                    let mapping = arrow_endpoint_mapping(*endpoint, resize_point)?;
                    let [transform] = transforms.as_mut_slice() else {
                        return Err(CoreError::InvalidCommand(
                            "arrow endpoint resize requires one selected object",
                        ));
                    };
                    transform.after = transform.before.then(mapping).validate()?;
                    return Ok(true);
                }
                *handle = effective_resize_handle(
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    modifiers.alt,
                );
                let after_bounds = resize_bounds(
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    *minimum_width,
                    *minimum_height,
                    InteractionModifiers {
                        shift: modifiers.shift || *preserve_aspect,
                        ..modifiers
                    },
                )?;
                let mapping = resize_mapping(*base_bounds, after_bounds, *origin_handle, *handle)?;
                for transform in transforms {
                    transform.after = transform.before.then(mapping).validate()?;
                }
            }
            Gesture::ReflowingText {
                anchor,
                origin_handle,
                handle,
                pointer_offset,
                base_bounds,
                prototype,
                preview,
                moved,
                ..
            } => {
                let beyond_threshold = squared_distance(*anchor, point) > DRAG_THRESHOLD_SQUARED;
                *moved |= beyond_threshold;
                if !beyond_threshold {
                    **preview = (**prototype).clone();
                    return Ok(true);
                }
                let resize_point = pointer_offset.apply(point)?;
                *handle = effective_resize_handle(
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    modifiers.alt,
                );
                **preview = text_reflow_object(
                    prototype,
                    *base_bounds,
                    *origin_handle,
                    resize_point,
                    modifiers.alt,
                )?;
            }
        }
        Ok(true)
    }

    /// Commits the final preview as one semantic command.
    pub fn pointer_release(
        &mut self,
        document: &mut EditorDocument,
        point: Point<GlobalLogical>,
        modifiers: InteractionModifiers,
    ) -> Result<InteractionResult, CoreError> {
        if self.gesture.is_none() {
            return Ok(InteractionResult::NoChange);
        }
        self.pointer_motion(point, modifiers)?;
        self.commit_pointer_preview(document)
    }

    /// Replaces the provisional height and face identities of an active text
    /// side-handle preview with metrics from the session's shaping engine.
    /// Returns `false` when the active gesture is not a text reflow.
    pub fn resolve_text_reflow(
        &mut self,
        height: f64,
        resolved_faces: Vec<String>,
    ) -> Result<bool, CoreError> {
        let Some(Gesture::ReflowingText {
            prototype, preview, ..
        }) = self.gesture.as_mut()
        else {
            return Ok(false);
        };
        if **preview == **prototype {
            return Ok(true);
        }
        if !height.is_finite() || height <= 0.0 {
            return Err(CoreError::InvalidGeometry(
                "resolved text reflow height must be positive and finite",
            ));
        }
        let local = preview.local_bounds;
        preview.local_bounds = Rect::from_xywh(local.min.x, local.min.y, local.width(), height)?;
        let SceneObjectPayload::Text(text) = &mut preview.payload else {
            return Err(CoreError::WrongObjectKind);
        };
        text.resolved_faces = resolved_faces
            .into_iter()
            .map(|face| face.into_boxed_str().into_string())
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .into_vec();
        preview.validate(usize::MAX)?;
        Ok(true)
    }

    /// Commits the already-updated transient preview without applying another
    /// pointer-motion step. Controllers use this after resolving text metrics
    /// for the exact release coordinate.
    pub fn commit_pointer_preview(
        &mut self,
        document: &mut EditorDocument,
    ) -> Result<InteractionResult, CoreError> {
        self.commit_gesture(document)
    }

    /// Drops transient geometry and restores the exact press-time selection.
    /// Document geometry and history were never changed by motion.
    pub fn abort_pointer(&mut self, document: &mut EditorDocument) -> bool {
        let Some(gesture) = self.gesture.take() else {
            return false;
        };
        document.selection = gesture.selection_before().clone();
        true
    }

    /// Handles terminal keys, deletion, and deterministic logical-pixel nudges.
    pub fn key_press(
        &mut self,
        document: &mut EditorDocument,
        key: EditorKey,
        modifiers: InteractionModifiers,
    ) -> Result<InteractionResult, CoreError> {
        match key {
            EditorKey::Escape => {
                self.abort_pointer(document);
                Ok(InteractionResult::CancelCapture)
            }
            EditorKey::Enter => {
                if self.gesture.is_some() {
                    let _ = self.commit_gesture(document)?;
                }
                if document
                    .capture_regions
                    .iter()
                    .any(|region| !region.rect.is_empty())
                {
                    Ok(InteractionResult::FinalizeCopy)
                } else {
                    Ok(InteractionResult::EnterDisabledNoRegions)
                }
            }
            EditorKey::Delete => {
                self.abort_pointer(document);
                if !document.selection.object_ids.is_empty() {
                    let ids = document.selection.object_ids.clone();
                    document.delete_objects(&ids)?;
                    Ok(InteractionResult::DocumentChanged)
                } else if !document.selection.region_ids.is_empty() {
                    let ids = document.selection.region_ids.clone();
                    document.delete_regions(&ids)?;
                    Ok(InteractionResult::DocumentChanged)
                } else {
                    Ok(InteractionResult::NoChange)
                }
            }
            EditorKey::ArrowLeft
            | EditorKey::ArrowRight
            | EditorKey::ArrowUp
            | EditorKey::ArrowDown => {
                self.abort_pointer(document);
                let distance = if modifiers.control {
                    VERY_ACCELERATED_NUDGE
                } else if modifiers.shift {
                    ACCELERATED_NUDGE
                } else {
                    NORMAL_NUDGE
                };
                let (dx, dy) = match key {
                    EditorKey::ArrowLeft => (-distance, 0.0),
                    EditorKey::ArrowRight => (distance, 0.0),
                    EditorKey::ArrowUp => (0.0, -distance),
                    EditorKey::ArrowDown => (0.0, distance),
                    _ => unreachable!(),
                };
                Self::nudge(document, dx, dy)
            }
        }
    }

    fn begin_move_regions(
        &mut self,
        document: &EditorDocument,
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
    ) -> Result<InteractionResult, CoreError> {
        let transforms = selected_region_transforms(document)?;
        if transforms.is_empty() {
            return Ok(InteractionResult::SelectionChanged);
        }
        self.gesture = Some(Gesture::MovingRegions {
            selection_before,
            anchor,
            transforms,
        });
        Ok(InteractionResult::GestureStarted(
            InteractionPhase::MovingRegions,
        ))
    }

    fn begin_move_objects(
        &mut self,
        document: &EditorDocument,
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
    ) -> Result<InteractionResult, CoreError> {
        let transforms = selected_object_transforms(document)?;
        if transforms.is_empty() {
            return Ok(InteractionResult::SelectionChanged);
        }
        self.gesture = Some(Gesture::MovingObjects {
            selection_before,
            anchor,
            transforms,
        });
        Ok(InteractionResult::GestureStarted(
            InteractionPhase::MovingObjects,
        ))
    }

    fn begin_resize(
        &mut self,
        document: &EditorDocument,
        selection_before: Selection,
        anchor: Point<GlobalLogical>,
        kind: SelectionKind,
        handle: ResizeHandle,
        press: ResizePress,
    ) -> Result<InteractionResult, CoreError> {
        let ResizePress {
            alt_cycle,
            preserve_pointer_offset,
        } = press;
        match kind {
            SelectionKind::Regions => {
                let transforms = selected_region_transforms(document)?;
                let base_bounds = region_transform_bounds(&transforms).ok_or(
                    CoreError::InvalidCommand("region resize has an empty selection"),
                )?;
                let (minimum_width, minimum_height) = minimum_group_size_for_regions(
                    &transforms,
                    base_bounds,
                    self.config.minimum_region_size,
                );
                let pointer_offset = if preserve_pointer_offset {
                    ResizeDragOffset::between(anchor, handle.position(base_bounds))
                } else {
                    ResizeDragOffset::ZERO
                };
                self.gesture = Some(Gesture::ResizingRegions {
                    selection_before,
                    origin_handle: handle,
                    handle,
                    pointer_offset,
                    base_bounds,
                    minimum_width,
                    minimum_height,
                    transforms,
                });
                Ok(InteractionResult::GestureStarted(
                    InteractionPhase::ResizingRegions(handle),
                ))
            }
            SelectionKind::Objects => {
                if matches!(handle, ResizeHandle::East | ResizeHandle::West)
                    && document.selection.object_ids.len() == 1
                {
                    let id = document.selection.object_ids[0];
                    let object = document.object(id)?;
                    if object.visible
                        && !object.locked
                        && matches!(object.payload, SceneObjectPayload::Text(_))
                        && axis_aligned_text_reflow_supported(object)
                    {
                        let prototype = Box::new(object.clone());
                        let pointer_offset = if preserve_pointer_offset {
                            ResizeDragOffset::between(
                                anchor,
                                handle.position(object.global_bounds()),
                            )
                        } else {
                            ResizeDragOffset::ZERO
                        };
                        self.gesture = Some(Gesture::ReflowingText {
                            selection_before,
                            anchor,
                            origin_handle: handle,
                            handle,
                            pointer_offset,
                            base_bounds: object.global_bounds(),
                            preview: prototype.clone(),
                            prototype,
                            alt_cycle,
                            moved: false,
                        });
                        return Ok(InteractionResult::GestureStarted(
                            InteractionPhase::ResizingObjects(handle),
                        ));
                    }
                }
                let transforms = selected_object_transforms(document)?;
                let base_bounds = selected_object_bounds(document).ok_or(
                    CoreError::InvalidCommand("object resize has an empty selection"),
                )?;
                let (minimum_width, minimum_height) =
                    minimum_group_size_for_objects(document, &transforms, base_bounds)?;
                let preserve_aspect = document.selection.object_ids.len() == 1
                    && document
                        .object(document.selection.object_ids[0])
                        .is_ok_and(|object| {
                            matches!(object.payload, SceneObjectPayload::Step(_))
                                || (handle.horizontal() != Edge::None
                                    && handle.vertical() != Edge::None
                                    && matches!(object.payload, SceneObjectPayload::Text(_)))
                        });
                let arrow_endpoint = selected_arrow_endpoint_resize(document, anchor);
                let pointer_offset = if preserve_pointer_offset {
                    ResizeDragOffset::between(
                        anchor,
                        arrow_endpoint.map_or_else(
                            || handle.position(base_bounds),
                            |endpoint| endpoint.moving,
                        ),
                    )
                } else {
                    ResizeDragOffset::ZERO
                };
                self.gesture = Some(Gesture::ResizingObjects {
                    selection_before,
                    anchor,
                    origin_handle: handle,
                    handle,
                    pointer_offset,
                    base_bounds,
                    minimum_width,
                    minimum_height,
                    transforms,
                    arrow_endpoint,
                    preserve_aspect,
                    alt_cycle,
                    moved: false,
                });
                Ok(InteractionResult::GestureStarted(
                    InteractionPhase::ResizingObjects(handle),
                ))
            }
        }
    }

    fn commit_gesture(
        &mut self,
        document: &mut EditorDocument,
    ) -> Result<InteractionResult, CoreError> {
        let Some(gesture) = self.gesture.take() else {
            return Ok(InteractionResult::NoChange);
        };
        let selection_before = gesture.selection_before().clone();
        let result = match gesture {
            Gesture::DraggingStepStart {
                prototype,
                preview,
                moved,
                ..
            } => {
                if !moved || prototype.payload == preview.payload {
                    Ok(InteractionResult::NoChange)
                } else {
                    document
                        .replace_object_payload(preview.id, preview.payload)
                        .map(|()| InteractionResult::GestureCommitted)
                }
            }
            Gesture::CreatingRegion {
                selection_mode,
                preview,
                ..
            } => {
                if preview.width() < self.config.minimum_region_size
                    || preview.height() < self.config.minimum_region_size
                {
                    document.selection = selection_before;
                    return Ok(InteractionResult::GestureDiscarded);
                }
                document.add_region(preview).map(|id| {
                    document.selection.select_region(id, selection_mode);
                    InteractionResult::GestureCommitted
                })
            }
            Gesture::CreatingObject {
                selection_mode,
                preview,
                moved,
                ..
            } => {
                if !moved && shape_creation_requires_drag(&preview.payload) {
                    document.selection = selection_before.clone();
                    Ok(InteractionResult::GestureDiscarded)
                } else {
                    add_created_object(document, *preview).map(|id| {
                        document.selection.select_object(id, selection_mode);
                        InteractionResult::GestureCommitted
                    })
                }
            }
            Gesture::SelectingObjects {
                selection_mode,
                preview,
                click_region,
                moved,
                ..
            } => {
                if !moved && let Some(id) = click_region {
                    document.selection = selection_before.clone();
                    document.selection.select_region(id, selection_mode);
                    return Ok(if document.selection == selection_before {
                        InteractionResult::NoChange
                    } else {
                        InteractionResult::SelectionChanged
                    });
                }
                apply_object_marquee_selection(
                    document,
                    &selection_before,
                    preview,
                    selection_mode,
                );
                Ok(if document.selection == selection_before {
                    InteractionResult::NoChange
                } else {
                    InteractionResult::SelectionChanged
                })
            }
            Gesture::MovingRegions { transforms, .. }
            | Gesture::ResizingRegions { transforms, .. } => {
                let transforms = changed_region_transforms(transforms);
                if transforms.is_empty() {
                    Ok(InteractionResult::NoChange)
                } else {
                    document
                        .execute(EditCommand::TransformRegions(transforms))
                        .map(|()| InteractionResult::GestureCommitted)
                }
            }
            Gesture::MovingObjects { transforms, .. }
            | Gesture::RotatingObjects { transforms, .. } => {
                let transforms = changed_object_transforms(transforms);
                if transforms.is_empty() {
                    Ok(InteractionResult::NoChange)
                } else {
                    document
                        .execute(EditCommand::TransformObjects(transforms))
                        .map(|()| InteractionResult::GestureCommitted)
                }
            }
            Gesture::ResizingObjects {
                transforms,
                alt_cycle,
                moved,
                ..
            } => {
                let transforms = changed_object_transforms(transforms);
                if transforms.is_empty() {
                    if !moved && let Some(target) = alt_cycle {
                        document
                            .selection
                            .select_object(target, SelectionMode::Replace);
                        Ok(if document.selection == selection_before {
                            InteractionResult::NoChange
                        } else {
                            InteractionResult::SelectionChanged
                        })
                    } else {
                        Ok(InteractionResult::NoChange)
                    }
                } else {
                    document
                        .execute(EditCommand::TransformObjects(transforms))
                        .map(|()| InteractionResult::GestureCommitted)
                }
            }
            Gesture::ReflowingText {
                prototype,
                preview,
                alt_cycle,
                moved,
                ..
            } => {
                if !moved || *prototype == *preview {
                    if !moved && let Some(target) = alt_cycle {
                        document
                            .selection
                            .select_object(target, SelectionMode::Replace);
                        Ok(if document.selection == selection_before {
                            InteractionResult::NoChange
                        } else {
                            InteractionResult::SelectionChanged
                        })
                    } else {
                        Ok(InteractionResult::NoChange)
                    }
                } else {
                    let SceneObjectPayload::Text(after_text) = preview.payload else {
                        return Err(CoreError::WrongObjectKind);
                    };
                    document
                        .edit_text_layout_and_transform(
                            preview.id,
                            after_text,
                            preview.local_bounds,
                            preview.transform,
                        )
                        .map(|()| InteractionResult::GestureCommitted)
                }
            }
        };
        if result.is_err() {
            document.selection = selection_before;
        }
        result
    }

    fn nudge(
        document: &mut EditorDocument,
        dx: f64,
        dy: f64,
    ) -> Result<InteractionResult, CoreError> {
        if !document.selection.object_ids.is_empty() {
            let mut transforms = selected_object_transforms(document)?;
            for transform in &mut transforms {
                transform.after = translated_affine(transform.before, dx, dy)?;
            }
            if transforms.is_empty() {
                return Ok(InteractionResult::NoChange);
            }
            document.execute(EditCommand::TransformObjects(transforms))?;
            Ok(InteractionResult::DocumentChanged)
        } else if !document.selection.region_ids.is_empty() {
            let mut transforms = selected_region_transforms(document)?;
            for transform in &mut transforms {
                transform.after = transform.before.translated(dx, dy)?;
            }
            document.execute(EditCommand::TransformRegions(transforms))?;
            Ok(InteractionResult::DocumentChanged)
        } else {
            Ok(InteractionResult::NoChange)
        }
    }

    /// A new step's visible handle starts at the circle's center. A dragged
    /// handle follows its retained tip.
    pub fn step_start_handle(&self, document: &EditorDocument) -> Option<Point<GlobalLogical>> {
        let [id] = document.selection.object_ids.as_slice() else {
            return None;
        };
        let object = document.object(*id).ok()?;
        if !object.visible || object.locked {
            return None;
        }
        let SceneObjectPayload::Step(step) = &object.payload else {
            return None;
        };
        Some(
            object
                .transform
                .transform_point(step.start_handle_point(object.local_bounds)),
        )
    }

    fn hit_selection_handle(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Option<HitTarget> {
        if !document.selection.object_ids.is_empty() {
            return object_selection_handle_hit(
                &document.scene_objects,
                &document.selection.object_ids,
                point,
                self.config,
            );
        }
        let bounds = selected_region_bounds(document)?;
        resize_handle_hit(
            ResizeHandle::ALL.map(|handle| (handle.position(bounds), handle)),
            point,
            self.config.handle_size * 0.5 + self.config.hit_slop,
        )
        .map(|handle| HitTarget::ResizeHandle {
            kind: SelectionKind::Regions,
            handle,
        })
    }

    fn object_hits(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<Vec<ObjectId>, CoreError> {
        document
            .scene_objects
            .iter()
            .rev()
            .filter_map(|object| match self.object_hit(object, point) {
                Ok(true) => Some(Ok(object.id)),
                Ok(false) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    fn next_object_cycle_target(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<Option<ObjectId>, CoreError> {
        let hits = self.object_hits(document, point)?;
        if hits.is_empty() {
            return Ok(None);
        }
        let current = hits
            .iter()
            .position(|id| document.selection.object_ids.contains(id));
        let index = current.map_or(0, |index| (index + 1) % hits.len());
        Ok(Some(hits[index]))
    }

    /// Returns the topmost visible annotation under `point`, ignoring the
    /// selected-object preference used for ordinary drag routing. This is the
    /// deterministic target used by double-click text re-entry.
    pub fn topmost_object_hit(
        &self,
        document: &EditorDocument,
        point: Point<GlobalLogical>,
    ) -> Result<Option<ObjectId>, CoreError> {
        point.validate()?;
        Ok(self.object_hits(document, point)?.into_iter().next())
    }

    fn object_hit(
        &self,
        object: &SceneObject,
        point: Point<GlobalLogical>,
    ) -> Result<bool, CoreError> {
        if !object.visible {
            return Ok(false);
        }
        if let SceneObjectPayload::Arrow(arrow) = &object.payload {
            return Ok(crate::shapes::arrow_polygons(object, arrow)
                .iter()
                .any(|poly| {
                    crate::shapes::contains(poly, point)
                        || poly
                            .iter()
                            .zip(poly.iter().cycle().skip(1))
                            .take(poly.len())
                            .any(|(a, b)| {
                                distance_to_segment(point, *a, *b) <= self.config.hit_slop
                            })
                }));
        }
        if !expanded_rect_contains(object.global_bounds(), point, self.config.hit_slop) {
            return Ok(false);
        }
        let inverse = object.transform.inverse()?;
        let local = inverse.transform_point(point);
        let tolerance = local_tolerance(inverse, self.config.hit_slop);
        let bounds = object.local_bounds;
        Ok(match &object.payload {
            SceneObjectPayload::Pencil(stroke) => {
                polyline_hit(&stroke.samples, local, stroke.width * 0.5 + tolerance)
            }
            SceneObjectPayload::Brush(stroke) => {
                polyline_hit(&stroke.samples, local, stroke.size * 0.5 + tolerance)
            }
            SceneObjectPayload::Rectangle(style)
                if style.shape != crate::config::ShapeKind::Rectangle =>
            {
                let points = crate::shapes::outline(style.shape, style.sides, bounds);
                (style.fill_color.alpha > 0. && crate::shapes::contains(&points, local))
                    || points
                        .iter()
                        .zip(points.iter().cycle().skip(1))
                        .take(points.len())
                        .any(|(a, b)| {
                            distance_to_segment(local, *a, *b)
                                <= style.stroke_width / 2. + tolerance
                        })
            }
            SceneObjectPayload::Rectangle(style) => shape_rect_hit(
                bounds,
                local,
                style.stroke_width,
                style.stroke_color.alpha,
                style.fill_color.alpha,
                tolerance,
            ),
            SceneObjectPayload::Ellipse(style) => ellipse_hit(
                bounds,
                local,
                style.stroke_width,
                style.stroke_color.alpha,
                style.fill_color.alpha,
                tolerance,
            ),
            SceneObjectPayload::Arrow(arrow) => {
                distance_to_segment(local, arrow.start, arrow.end)
                    <= arrow.stroke_width * 0.5 + tolerance
                    || squared_distance(local, arrow.end) <= (arrow.head_size + tolerance).powi(2)
            }
            SceneObjectPayload::Eraser { samples, width, .. } => {
                polyline_hit(samples, local, *width * 0.5 + tolerance)
            }
            SceneObjectPayload::Step(step) => {
                let geometry = StepGeometry::new(bounds, step.start);
                ellipse_hit(bounds, local, 0.0, 0.0, 1.0, tolerance)
                    || geometry.contains(local)
                    || geometry.pointer.is_some_and(|[a, b, c]| {
                        [(a, b), (b, c), (c, a)]
                            .into_iter()
                            .any(|(a, b)| distance_to_segment(local, a, b) <= tolerance)
                    })
            }
            SceneObjectPayload::Text(_)
            | SceneObjectPayload::Highlight { .. }
            | SceneObjectPayload::BlurHighlight { .. }
            | SceneObjectPayload::Blur { .. }
            | SceneObjectPayload::SmartCensor
            | SceneObjectPayload::Pixelate { .. }
            | SceneObjectPayload::StrongBlur { .. }
            | SceneObjectPayload::StrongPixelate { .. } => {
                expanded_rect_contains(bounds, local, tolerance)
            }
        })
    }
}

/// Shared handle hit testing for the editor's pointer routing and hover cursor.
/// Rotation occupies the exterior of each corner, beyond the resize hit area.
pub fn object_selection_handle_hit(
    objects: &[SceneObject],
    selected: &[ObjectId],
    point: Point<GlobalLogical>,
    config: InteractionConfig,
) -> Option<HitTarget> {
    let objects = editable_selected_objects(objects, selected);
    let radius = config.handle_size * 0.5 + config.hit_slop;
    if let [object] = objects.as_slice()
        && let SceneObjectPayload::Step(step) = &object.payload
    {
        let center = object
            .transform
            .transform_point(step.start_handle_point(object.local_bounds));
        if (point.x - center.x).abs() <= radius && (point.y - center.y).abs() <= radius {
            return Some(HitTarget::StepStartHandle(object.id));
        }
    }
    let bounds = editable_selection_bounds(&objects)?;
    let handle = if let [object] = objects.as_slice()
        && let Some(handles) = arrow_endpoint_handles(object)
    {
        resize_handle_hit(handles, point, radius)
    } else {
        resize_handle_hit(
            ResizeHandle::ALL.map(|handle| (handle.position(bounds), handle)),
            point,
            radius,
        )
    };
    if let Some(handle) = handle {
        return Some(HitTarget::ResizeHandle {
            kind: SelectionKind::Objects,
            handle,
        });
    }
    let (corners, _) = rotation_geometry(&objects)?;
    let outer_radius = radius + 12.0;
    corners.iter().enumerate().find_map(|(index, corner)| {
        let dx = point.x - corner.x;
        let dy = point.y - corner.y;
        let previous = corners[(index + 3) % 4];
        let next = corners[(index + 1) % 4];
        let outward_previous = dx.mul_add(corner.x - previous.x, dy * (corner.y - previous.y))
            / (corner.x - previous.x).hypot(corner.y - previous.y);
        let outward_next = dx.mul_add(corner.x - next.x, dy * (corner.y - next.y))
            / (corner.x - next.x).hypot(corner.y - next.y);
        // Both adjacent edges must point away from the pointer, placing it
        // outside the corner even after the object has already been rotated.
        (squared_distance(*corner, point) <= outer_radius * outer_radius
            && outward_previous > 0.0
            && outward_next > 0.0
            && (outward_previous > radius || outward_next > radius))
            .then_some(HitTarget::RotationHandle)
    })
}

fn resize_handle_hit(
    handles: impl IntoIterator<Item = (Point<GlobalLogical>, ResizeHandle)>,
    point: Point<GlobalLogical>,
    radius: f64,
) -> Option<ResizeHandle> {
    handles
        .into_iter()
        .filter(|(center, _)| {
            (point.x - center.x).abs() <= radius && (point.y - center.y).abs() <= radius
        })
        .min_by(|(a, _), (b, _)| {
            squared_distance(*a, point).total_cmp(&squared_distance(*b, point))
        })
        .map(|(_, handle)| handle)
}

fn editable_selected_objects<'a>(
    objects: &'a [SceneObject],
    selected: &[ObjectId],
) -> Vec<&'a SceneObject> {
    objects
        .iter()
        .filter(|object| object.visible && !object.locked && selected.contains(&object.id))
        .collect()
}

fn editable_selection_bounds(objects: &[&SceneObject]) -> Option<Rect<GlobalLogical>> {
    if let [object] = objects
        && matches!(object.payload, SceneObjectPayload::Step(_))
    {
        return Some(object.transform.transform_rect_bounds(object.local_bounds));
    }
    objects
        .iter()
        .map(|object| object.global_bounds())
        .reduce(Rect::union_bounds)
}

fn rotation_geometry(objects: &[&SceneObject]) -> Option<([Point<GlobalLogical>; 4], f64)> {
    use crate::selection_geometry::{object_selection_bounds, object_selection_outline_points};
    if let [object] = objects {
        let angle = if let SceneObjectPayload::Arrow(arrow) = &object.payload {
            let start = object.transform.transform_point(arrow.start);
            let end = object.transform.transform_point(arrow.end);
            (end.y - start.y).atan2(end.x - start.x)
        } else {
            object.transform.yx.atan2(object.transform.xx)
        };
        return Some((object_selection_outline_points(object), angle));
    }
    let bounds = objects
        .iter()
        .filter_map(|object| object_selection_bounds(object))
        .reduce(Rect::union_bounds)?;
    Some((
        [
            bounds.min,
            Point::new(bounds.max.x, bounds.min.y),
            bounds.max,
            Point::new(bounds.min.x, bounds.max.y),
        ],
        0.0,
    ))
}

fn selected_arrow_endpoint_handles(
    document: &EditorDocument,
) -> Option<[(Point<GlobalLogical>, ResizeHandle); 2]> {
    let [id] = document.selection.object_ids.as_slice() else {
        return None;
    };
    let object = document.object(*id).ok()?;
    if !object.visible || object.locked {
        return None;
    }
    arrow_endpoint_handles(object)
}

fn arrow_endpoint_handles(
    object: &SceneObject,
) -> Option<[(Point<GlobalLogical>, ResizeHandle); 2]> {
    let SceneObjectPayload::Arrow(arrow) = &object.payload else {
        return None;
    };
    let bounds = object.global_bounds();
    let endpoint = |point: Point<Local>| {
        let point = object.transform.transform_point(point);
        let handle = ResizeHandle::ALL
            .into_iter()
            .min_by(|first, second| {
                squared_distance(point, first.position(bounds))
                    .total_cmp(&squared_distance(point, second.position(bounds)))
            })
            .expect("the fixed resize-handle set is non-empty");
        (point, handle)
    };
    Some([endpoint(arrow.start), endpoint(arrow.end)])
}

fn selected_arrow_endpoint_resize(
    document: &EditorDocument,
    anchor: Point<GlobalLogical>,
) -> Option<ArrowEndpointResize> {
    let handles = selected_arrow_endpoint_handles(document)?;
    let [(start, _), (end, _)] = handles;
    if squared_distance(anchor, start) <= squared_distance(anchor, end) {
        Some(ArrowEndpointResize {
            moving: start,
            fixed: end,
        })
    } else {
        Some(ArrowEndpointResize {
            moving: end,
            fixed: start,
        })
    }
}

fn arrow_endpoint_mapping(
    endpoint: ArrowEndpointResize,
    pointer: Point<GlobalLogical>,
) -> Result<Affine<GlobalLogical, GlobalLogical>, CoreError> {
    let source_x = endpoint.moving.x - endpoint.fixed.x;
    let source_y = endpoint.moving.y - endpoint.fixed.y;
    let source_length_squared = source_x.mul_add(source_x, source_y * source_y);
    if source_length_squared <= f64::EPSILON {
        return Err(CoreError::InvalidGeometry(
            "arrow endpoints must not coincide before resizing",
        ));
    }

    let mut target_x = pointer.x - endpoint.fixed.x;
    let mut target_y = pointer.y - endpoint.fixed.y;
    let target_length = target_x.hypot(target_y);
    if target_length < MINIMUM_OBJECT_SIZE {
        let source_length = source_length_squared.sqrt();
        target_x = source_x / source_length * MINIMUM_OBJECT_SIZE;
        target_y = source_y / source_length * MINIMUM_OBJECT_SIZE;
    }

    let scale_cosine = source_x.mul_add(target_x, source_y * target_y) / source_length_squared;
    let scale_sine = source_x.mul_add(target_y, -source_y * target_x) / source_length_squared;
    let translate_x =
        endpoint.fixed.x - scale_cosine.mul_add(endpoint.fixed.x, -scale_sine * endpoint.fixed.y);
    let translate_y =
        endpoint.fixed.y - scale_sine.mul_add(endpoint.fixed.x, scale_cosine * endpoint.fixed.y);
    Affine::new(
        scale_cosine,
        -scale_sine,
        scale_sine,
        scale_cosine,
        translate_x,
        translate_y,
    )
    .validate()
}

fn apply_object_marquee_selection(
    document: &mut EditorDocument,
    selection_before: &Selection,
    marquee: Rect<GlobalLogical>,
    mode: SelectionMode,
) {
    let hits = if marquee.is_empty() {
        Vec::new()
    } else {
        document
            .scene_objects
            .iter()
            .filter(|object| object.visible && object.global_bounds().intersects(marquee))
            .map(|object| object.id)
            .collect::<Vec<_>>()
    };

    document.selection = selection_before.clone();
    match mode {
        SelectionMode::Replace => {
            document.selection.clear();
            document.selection.object_ids = hits;
        }
        SelectionMode::Add if !hits.is_empty() => {
            document.selection.region_ids.clear();
            for id in hits {
                if !document.selection.object_ids.contains(&id) {
                    document.selection.object_ids.push(id);
                }
            }
        }
        SelectionMode::Toggle if !hits.is_empty() => {
            document.selection.region_ids.clear();
            for id in hits {
                if let Some(index) = document
                    .selection
                    .object_ids
                    .iter()
                    .position(|candidate| *candidate == id)
                {
                    document.selection.object_ids.remove(index);
                } else {
                    document.selection.object_ids.push(id);
                }
            }
        }
        SelectionMode::Add | SelectionMode::Toggle => {}
    }
}

fn add_created_object(
    document: &mut EditorDocument,
    object: SceneObject,
) -> Result<ObjectId, CoreError> {
    if matches!(object.payload, SceneObjectPayload::Step(_)) {
        document.add_step_object(object)
    } else {
        document.add_object(object)
    }
}

fn selected_region_transforms(
    document: &EditorDocument,
) -> Result<Vec<RegionTransform>, CoreError> {
    document
        .selection
        .region_ids
        .iter()
        .map(|id| {
            let before = document.region(*id)?.rect;
            Ok(RegionTransform {
                id: *id,
                before,
                after: before,
            })
        })
        .collect()
}

fn selected_object_transforms(
    document: &EditorDocument,
) -> Result<Vec<ObjectTransform>, CoreError> {
    document
        .selection
        .object_ids
        .iter()
        .filter_map(|id| match document.object(*id) {
            Ok(object) if !object.locked => Some(Ok(ObjectTransform {
                id: *id,
                before: object.transform,
                after: object.transform,
            })),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn selected_region_bounds(document: &EditorDocument) -> Option<Rect<GlobalLogical>> {
    document
        .selection
        .region_ids
        .iter()
        .filter_map(|id| document.region(*id).ok().map(|region| region.rect))
        .reduce(Rect::union_bounds)
}

fn selected_object_bounds(document: &EditorDocument) -> Option<Rect<GlobalLogical>> {
    if let [id] = document.selection.object_ids.as_slice()
        && let Ok(object) = document.object(*id)
        && object.visible
        && !object.locked
        && matches!(object.payload, SceneObjectPayload::Step(_))
    {
        return Some(object.transform.transform_rect_bounds(object.local_bounds));
    }
    document
        .selection
        .object_ids
        .iter()
        .filter_map(|id| {
            document
                .object(*id)
                .ok()
                .filter(|object| object.visible && !object.locked)
                .map(SceneObject::global_bounds)
        })
        .reduce(Rect::union_bounds)
}

fn region_transform_bounds(transforms: &[RegionTransform]) -> Option<Rect<GlobalLogical>> {
    transforms
        .iter()
        .map(|transform| transform.before)
        .reduce(Rect::union_bounds)
}

fn minimum_group_size_for_regions(
    transforms: &[RegionTransform],
    bounds: Rect<GlobalLogical>,
    minimum: f64,
) -> (f64, f64) {
    transforms.iter().fold((minimum, minimum), |result, item| {
        (
            result.0.max(minimum * bounds.width() / item.before.width()),
            result
                .1
                .max(minimum * bounds.height() / item.before.height()),
        )
    })
}

fn minimum_group_size_for_objects(
    document: &EditorDocument,
    transforms: &[ObjectTransform],
    bounds: Rect<GlobalLogical>,
) -> Result<(f64, f64), CoreError> {
    transforms.iter().try_fold(
        (MINIMUM_OBJECT_SIZE, MINIMUM_OBJECT_SIZE),
        |result, item| {
            let object = document.object(item.id)?;
            let object_bounds = object.transform.transform_rect_bounds(object.local_bounds);
            Ok((
                result
                    .0
                    .max(MINIMUM_OBJECT_SIZE * bounds.width() / object_bounds.width()),
                result
                    .1
                    .max(MINIMUM_OBJECT_SIZE * bounds.height() / object_bounds.height()),
            ))
        },
    )
}

fn changed_region_transforms(transforms: Vec<RegionTransform>) -> Vec<RegionTransform> {
    transforms
        .into_iter()
        .filter(|transform| transform.before != transform.after)
        .collect()
}

fn changed_object_transforms(transforms: Vec<ObjectTransform>) -> Vec<ObjectTransform> {
    transforms
        .into_iter()
        .filter(|transform| transform.before != transform.after)
        .collect()
}

fn tool_matches_object(tool: ToolKind, kind: SceneObjectKind) -> bool {
    matches!(
        (tool, kind),
        (ToolKind::Pencil, SceneObjectKind::Pencil)
            | (ToolKind::Brush, SceneObjectKind::Brush)
            | (ToolKind::Rectangle, SceneObjectKind::Rectangle)
            | (ToolKind::Ellipse, SceneObjectKind::Ellipse)
            | (ToolKind::Arrow, SceneObjectKind::Arrow)
            | (ToolKind::Step, SceneObjectKind::Step)
            | (ToolKind::Text, SceneObjectKind::Text)
            | (ToolKind::Highlight, SceneObjectKind::Highlight)
            | (ToolKind::BlurHighlight, SceneObjectKind::BlurHighlight)
            | (ToolKind::Blur, SceneObjectKind::Blur)
            | (ToolKind::SmartCensor, SceneObjectKind::SmartCensor)
            | (ToolKind::Pixelate, SceneObjectKind::Pixelate)
            | (ToolKind::StrongBlur, SceneObjectKind::StrongBlur)
            | (ToolKind::StrongPixelate, SceneObjectKind::StrongPixelate)
            | (ToolKind::Eraser, SceneObjectKind::Eraser)
    )
}

const fn shape_creation_requires_drag(payload: &SceneObjectPayload) -> bool {
    matches!(
        payload,
        SceneObjectPayload::Rectangle(_)
            | SceneObjectPayload::Ellipse(_)
            | SceneObjectPayload::Highlight { .. }
            | SceneObjectPayload::BlurHighlight { .. }
            | SceneObjectPayload::SmartCensor
    )
}

fn rect_from_points(
    first: Point<GlobalLogical>,
    second: Point<GlobalLogical>,
) -> Result<Rect<GlobalLogical>, CoreError> {
    Rect::from_min_max(
        Point::new(first.x.min(second.x), first.y.min(second.y)),
        Point::new(first.x.max(second.x), first.y.max(second.y)),
    )
}

/// Constrains a line endpoint to the nearest 45-degree direction from `anchor`
/// while preserving the pointer's radial distance from that anchor.
pub fn snap_line_endpoint_45(
    anchor: Point<GlobalLogical>,
    pointer: Point<GlobalLogical>,
) -> Result<Point<GlobalLogical>, CoreError> {
    anchor.validate()?;
    pointer.validate()?;
    let dx = pointer.x - anchor.x;
    let dy = pointer.y - anchor.y;
    let radius = dx.hypot(dy);
    if radius <= f64::EPSILON {
        return Ok(anchor);
    }

    let angle = dy.atan2(dx);
    let eighth_turn = std::f64::consts::FRAC_PI_4 * 0.5;
    let diagonal = std::f64::consts::FRAC_1_SQRT_2;
    let (direction_x, direction_y) = if angle < -7.0 * eighth_turn || angle >= 7.0 * eighth_turn {
        (-1.0, 0.0)
    } else if angle < -5.0 * eighth_turn {
        (-diagonal, -diagonal)
    } else if angle < -3.0 * eighth_turn {
        (0.0, -1.0)
    } else if angle < -eighth_turn {
        (diagonal, -diagonal)
    } else if angle < eighth_turn {
        (1.0, 0.0)
    } else if angle < 3.0 * eighth_turn {
        (diagonal, diagonal)
    } else if angle < 5.0 * eighth_turn {
        (0.0, 1.0)
    } else {
        (-diagonal, diagonal)
    };
    Ok(Point::new(
        anchor.x + radius * direction_x,
        anchor.y + radius * direction_y,
    ))
}

fn creation_bounds(
    anchor: Point<GlobalLogical>,
    pointer: Point<GlobalLogical>,
    aspect_ratio: f64,
    modifiers: InteractionModifiers,
) -> Result<Rect<GlobalLogical>, CoreError> {
    let mut dx = pointer.x - anchor.x;
    let mut dy = pointer.y - anchor.y;
    let sign_x = if dx < 0.0 { -1.0 } else { 1.0 };
    let sign_y = if dy < 0.0 { -1.0 } else { 1.0 };
    dx = dx.abs().max(MINIMUM_OBJECT_SIZE);
    dy = dy.abs().max(MINIMUM_OBJECT_SIZE);
    if modifiers.shift {
        if dx / dy > aspect_ratio {
            dy = dx / aspect_ratio;
        } else {
            dx = dy * aspect_ratio;
        }
    }
    let opposite = Point::new(anchor.x + sign_x * dx, anchor.y + sign_y * dy);
    if modifiers.alt {
        Rect::from_min_max(
            Point::new(anchor.x - dx, anchor.y - dy),
            Point::new(anchor.x + dx, anchor.y + dy),
        )
    } else {
        rect_from_points(anchor, opposite)
    }
}

fn object_with_global_bounds(
    prototype: &SceneObject,
    bounds: Rect<GlobalLogical>,
) -> Result<SceneObject, CoreError> {
    let local = prototype.local_bounds;
    let scale_x = bounds.width() / local.width();
    let scale_y = bounds.height() / local.height();
    let mut object = prototype.clone();
    object.transform = Affine::new(
        scale_x,
        0.0,
        0.0,
        scale_y,
        bounds.min.x - local.min.x * scale_x,
        bounds.min.y - local.min.y * scale_y,
    );
    object.validate(usize::MAX)?;
    Ok(object)
}

fn object_with_creation_bounds(
    prototype: &SceneObject,
    bounds: Rect<GlobalLogical>,
) -> Result<SceneObject, CoreError> {
    if !matches!(
        &prototype.payload,
        SceneObjectPayload::Rectangle(_)
            | SceneObjectPayload::Ellipse(_)
            | SceneObjectPayload::Highlight { .. }
            | SceneObjectPayload::BlurHighlight { .. }
            | SceneObjectPayload::SmartCensor
            | SceneObjectPayload::Blur { .. }
            | SceneObjectPayload::Pixelate { .. }
            | SceneObjectPayload::StrongBlur { .. }
            | SceneObjectPayload::StrongPixelate { .. }
    ) {
        return object_with_global_bounds(prototype, bounds);
    }
    let local = prototype.local_bounds;
    let mut object = prototype.clone();
    object.local_bounds =
        Rect::from_xywh(local.min.x, local.min.y, bounds.width(), bounds.height())?;
    object.transform = Affine::new(
        1.0,
        0.0,
        0.0,
        1.0,
        bounds.min.x - local.min.x,
        bounds.min.y - local.min.y,
    );
    object.validate(usize::MAX)?;
    Ok(object)
}

fn arrow_creation_object(
    prototype: &SceneObject,
    anchor: Point<GlobalLogical>,
    pointer: Point<GlobalLogical>,
) -> Result<SceneObject, CoreError> {
    let mut object = prototype.clone();
    let SceneObjectPayload::Arrow(arrow) = &mut object.payload else {
        return Err(CoreError::WrongObjectKind);
    };
    let end = Point::<Local>::new(pointer.x - anchor.x, pointer.y - anchor.y);
    arrow.start = Point::new(0.0, 0.0);
    arrow.end = end;

    let mut min_x = end.x.min(0.0);
    let mut max_x = end.x.max(0.0);
    let mut min_y = end.y.min(0.0);
    let mut max_y = end.y.max(0.0);
    if max_x - min_x < MINIMUM_OBJECT_SIZE {
        min_x -= MINIMUM_OBJECT_SIZE * 0.5;
        max_x += MINIMUM_OBJECT_SIZE * 0.5;
    }
    if max_y - min_y < MINIMUM_OBJECT_SIZE {
        min_y -= MINIMUM_OBJECT_SIZE * 0.5;
        max_y += MINIMUM_OBJECT_SIZE * 0.5;
    }
    object.local_bounds = Rect::from_min_max(Point::new(min_x, min_y), Point::new(max_x, max_y))?;
    object.transform = Affine::new(1.0, 0.0, 0.0, 1.0, anchor.x, anchor.y);
    object.validate(usize::MAX)?;
    Ok(object)
}

fn step_creation_object(
    prototype: &SceneObject,
    center: Point<GlobalLogical>,
) -> Result<SceneObject, CoreError> {
    if !matches!(&prototype.payload, SceneObjectPayload::Step(_)) {
        return Err(CoreError::WrongObjectKind);
    }
    let local = prototype.local_bounds;
    let mut object = prototype.clone();
    object.transform = Affine::new(
        1.0,
        0.0,
        0.0,
        1.0,
        center.x - local.min.x - local.width() / 2.0,
        center.y - local.min.y - local.height() / 2.0,
    );
    object.validate(usize::MAX)?;
    Ok(object)
}

fn text_creation_object(
    prototype: &SceneObject,
    anchor: Point<GlobalLogical>,
    pointer: Point<GlobalLogical>,
    moved: bool,
) -> Result<SceneObject, CoreError> {
    let mut object = prototype.clone();
    let local = prototype.local_bounds;
    let (x, y, width) = if moved {
        (
            anchor.x.min(pointer.x),
            anchor.y.min(pointer.y),
            (pointer.x - anchor.x).abs().max(MINIMUM_OBJECT_SIZE),
        )
    } else {
        (anchor.x, anchor.y, local.width())
    };
    object.local_bounds = Rect::from_xywh(local.min.x, local.min.y, width, local.height())?;
    object.transform = Affine::new(1.0, 0.0, 0.0, 1.0, x - local.min.x, y - local.min.y);
    let SceneObjectPayload::Text(text) = &mut object.payload else {
        return Err(CoreError::WrongObjectKind);
    };
    text.wrap_width = moved.then_some(width);
    text.box_height = moved.then_some((pointer.y - anchor.y).abs().max(MINIMUM_OBJECT_SIZE));
    object.local_bounds.max.y = object.local_bounds.min.y
        + object
            .local_bounds
            .height()
            .max(text.box_height.unwrap_or(0.));
    object.validate(usize::MAX)?;
    Ok(object)
}

fn axis_aligned_text_reflow_supported(object: &SceneObject) -> bool {
    object.transform.xx.abs() > f64::EPSILON
        && object.transform.yy > 0.0
        && object.transform.xy == 0.0
        && object.transform.yx == 0.0
}

fn text_reflow_object(
    prototype: &SceneObject,
    base_bounds: Rect<GlobalLogical>,
    handle: ResizeHandle,
    pointer: Point<GlobalLogical>,
    from_center: bool,
) -> Result<SceneObject, CoreError> {
    if !matches!(handle, ResizeHandle::East | ResizeHandle::West)
        || !axis_aligned_text_reflow_supported(prototype)
    {
        return Err(CoreError::InvalidCommand(
            "text reflow requires an axis-aligned horizontal side handle",
        ));
    }
    let after_bounds = resize_bounds(
        base_bounds,
        handle,
        pointer,
        MINIMUM_OBJECT_SIZE,
        base_bounds.height(),
        InteractionModifiers {
            alt: from_center,
            ..InteractionModifiers::default()
        },
    )?;
    let local = prototype.local_bounds;
    let horizontal_scale = prototype.transform.xx.abs();
    let width =
        (after_bounds.width() / horizontal_scale).max(MINIMUM_OBJECT_SIZE / horizontal_scale);
    let effective_edge = effective_resized_edge(
        base_bounds.min.x,
        base_bounds.max.x,
        pointer.x,
        handle.horizontal(),
        from_center,
    );
    let flipped = effective_edge != handle.horizontal();
    let xx = if flipped {
        -prototype.transform.xx
    } else {
        prototype.transform.xx
    };
    let min_x = local.min.x;
    let max_x = min_x + width;
    let tx = if xx.is_sign_positive() {
        after_bounds.min.x - xx * min_x
    } else {
        after_bounds.max.x - xx * min_x
    };
    let mut object = prototype.clone();
    object.local_bounds = Rect::from_min_max(
        Point::new(min_x, local.min.y),
        Point::new(max_x, local.max.y),
    )?;
    object.transform = Affine::new(
        xx,
        prototype.transform.xy,
        prototype.transform.yx,
        prototype.transform.yy,
        tx,
        prototype.transform.ty,
    );
    let SceneObjectPayload::Text(text) = &mut object.payload else {
        return Err(CoreError::WrongObjectKind);
    };
    text.wrap_width = Some(object.local_bounds.width());
    object.validate(usize::MAX)?;
    Ok(object)
}

fn translated_affine(
    affine: Affine<Local, GlobalLogical>,
    dx: f64,
    dy: f64,
) -> Result<Affine<Local, GlobalLogical>, CoreError> {
    Affine::new(
        affine.xx,
        affine.xy,
        affine.yx,
        affine.yy,
        affine.tx + dx,
        affine.ty + dy,
    )
    .validate()
}

fn resize_bounds(
    base: Rect<GlobalLogical>,
    handle: ResizeHandle,
    pointer: Point<GlobalLogical>,
    minimum_width: f64,
    minimum_height: f64,
    modifiers: InteractionModifiers,
) -> Result<Rect<GlobalLogical>, CoreError> {
    let center_x = (base.min.x + base.max.x) * 0.5;
    let center_y = (base.min.y + base.max.y) * 0.5;
    let horizontal = handle.horizontal();
    let vertical = handle.vertical();
    let effective_horizontal =
        effective_resized_edge(base.min.x, base.max.x, pointer.x, horizontal, modifiers.alt);
    let effective_vertical =
        effective_resized_edge(base.min.y, base.max.y, pointer.y, vertical, modifiers.alt);
    let (mut min_x, mut max_x) = resized_axis(
        base.min.x,
        base.max.x,
        pointer.x,
        horizontal,
        minimum_width,
        modifiers.alt,
    );
    let (mut min_y, mut max_y) = resized_axis(
        base.min.y,
        base.max.y,
        pointer.y,
        vertical,
        minimum_height,
        modifiers.alt,
    );

    if modifiers.shift {
        let scale_x = (max_x - min_x) / base.width();
        let scale_y = (max_y - min_y) / base.height();
        let requested_scale = match (horizontal, vertical) {
            (Edge::None, _) => scale_y,
            (_, Edge::None) => scale_x,
            _ if (scale_x - 1.0).abs() >= (scale_y - 1.0).abs() => scale_x,
            _ => scale_y,
        };
        let minimum_scale = (minimum_width / base.width()).max(minimum_height / base.height());
        let scale = requested_scale.max(minimum_scale);
        let width = base.width() * scale;
        let height = base.height() * scale;
        (min_x, max_x) = place_axis(
            base.min.x,
            base.max.x,
            center_x,
            width,
            horizontal,
            effective_horizontal,
            modifiers.alt,
        );
        (min_y, max_y) = place_axis(
            base.min.y,
            base.max.y,
            center_y,
            height,
            vertical,
            effective_vertical,
            modifiers.alt,
        );
    }
    Rect::from_min_max(Point::new(min_x, min_y), Point::new(max_x, max_y))
}

fn resized_axis(
    minimum: f64,
    maximum: f64,
    pointer: f64,
    edge: Edge,
    minimum_size: f64,
    from_center: bool,
) -> (f64, f64) {
    if edge == Edge::None {
        return (minimum, maximum);
    }
    let center = (minimum + maximum) * 0.5;
    let effective_edge = effective_resized_edge(minimum, maximum, pointer, edge, from_center);
    if from_center {
        let half = (pointer - center).abs().max(minimum_size * 0.5);
        (center - half, center + half)
    } else {
        let fixed = match edge {
            Edge::Minimum => maximum,
            Edge::Maximum => minimum,
            Edge::None => unreachable!(),
        };
        let size = (pointer - fixed).abs().max(minimum_size);
        place_axis(minimum, maximum, center, size, edge, effective_edge, false)
    }
}

fn effective_resize_handle(
    base: Rect<GlobalLogical>,
    origin: ResizeHandle,
    pointer: Point<GlobalLogical>,
    from_center: bool,
) -> ResizeHandle {
    let horizontal = effective_resized_edge(
        base.min.x,
        base.max.x,
        pointer.x,
        origin.horizontal(),
        from_center,
    );
    let vertical = effective_resized_edge(
        base.min.y,
        base.max.y,
        pointer.y,
        origin.vertical(),
        from_center,
    );
    match (horizontal, vertical) {
        (Edge::Minimum, Edge::Minimum) => ResizeHandle::NorthWest,
        (Edge::None, Edge::Minimum) => ResizeHandle::North,
        (Edge::Maximum, Edge::Minimum) => ResizeHandle::NorthEast,
        (Edge::Maximum, Edge::None) => ResizeHandle::East,
        (Edge::Maximum, Edge::Maximum) => ResizeHandle::SouthEast,
        (Edge::None, Edge::Maximum) => ResizeHandle::South,
        (Edge::Minimum, Edge::Maximum) => ResizeHandle::SouthWest,
        (Edge::Minimum, Edge::None) => ResizeHandle::West,
        (Edge::None, Edge::None) => unreachable!("a resize handle always owns at least one axis"),
    }
}

fn effective_resized_edge(
    minimum: f64,
    maximum: f64,
    pointer: f64,
    origin: Edge,
    from_center: bool,
) -> Edge {
    if origin == Edge::None {
        return Edge::None;
    }
    let pivot = if from_center {
        (minimum + maximum) * 0.5
    } else {
        match origin {
            Edge::Minimum => maximum,
            Edge::Maximum => minimum,
            Edge::None => unreachable!(),
        }
    };
    if pointer < pivot {
        Edge::Minimum
    } else if pointer > pivot {
        Edge::Maximum
    } else {
        origin
    }
}

fn place_axis(
    minimum: f64,
    maximum: f64,
    center: f64,
    size: f64,
    origin_edge: Edge,
    effective_edge: Edge,
    from_center: bool,
) -> (f64, f64) {
    if from_center || origin_edge == Edge::None {
        return (center - size * 0.5, center + size * 0.5);
    }
    let fixed = match origin_edge {
        Edge::Minimum => maximum,
        Edge::Maximum => minimum,
        Edge::None => unreachable!(),
    };
    match effective_edge {
        Edge::Minimum => (fixed - size, fixed),
        Edge::Maximum => (fixed, fixed + size),
        Edge::None => unreachable!("an owned resize axis cannot become inactive"),
    }
}

fn resize_mapping(
    before: Rect<GlobalLogical>,
    after: Rect<GlobalLogical>,
    origin_handle: ResizeHandle,
    effective_handle: ResizeHandle,
) -> Result<Affine<GlobalLogical, GlobalLogical>, CoreError> {
    if before.is_empty() || after.is_empty() {
        return Err(CoreError::InvalidGeometry(
            "selection resize bounds must not be empty",
        ));
    }
    let flip_x = origin_handle.horizontal() != Edge::None
        && origin_handle.horizontal() != effective_handle.horizontal();
    let flip_y = origin_handle.vertical() != Edge::None
        && origin_handle.vertical() != effective_handle.vertical();
    let scale_x = after.width() / before.width() * if flip_x { -1.0 } else { 1.0 };
    let scale_y = after.height() / before.height() * if flip_y { -1.0 } else { 1.0 };
    let target_x = if flip_x { after.max.x } else { after.min.x };
    let target_y = if flip_y { after.max.y } else { after.min.y };
    Affine::new(
        scale_x,
        0.0,
        0.0,
        scale_y,
        target_x - before.min.x * scale_x,
        target_y - before.min.y * scale_y,
    )
    .validate()
}

fn expanded_rect_contains<S: crate::geometry::CoordinateSpace>(
    rect: Rect<S>,
    point: Point<S>,
    amount: f64,
) -> bool {
    point.x >= rect.min.x - amount
        && point.x <= rect.max.x + amount
        && point.y >= rect.min.y - amount
        && point.y <= rect.max.y + amount
}

fn rect_edge_hit(rect: Rect<GlobalLogical>, point: Point<GlobalLogical>, tolerance: f64) -> bool {
    if !expanded_rect_contains(rect, point, tolerance) {
        return false;
    }
    let horizontal = point.x >= rect.min.x - tolerance
        && point.x <= rect.max.x + tolerance
        && ((point.y - rect.min.y).abs() <= tolerance || (point.y - rect.max.y).abs() <= tolerance);
    let vertical = point.y >= rect.min.y - tolerance
        && point.y <= rect.max.y + tolerance
        && ((point.x - rect.min.x).abs() <= tolerance || (point.x - rect.max.x).abs() <= tolerance);
    horizontal || vertical
}

fn local_tolerance(inverse: Affine<GlobalLogical, Local>, global_tolerance: f64) -> f64 {
    let x_scale = inverse.xx.hypot(inverse.yx);
    let y_scale = inverse.xy.hypot(inverse.yy);
    global_tolerance * x_scale.max(y_scale)
}

fn polyline_hit(samples: &[crate::scene::StrokeSample], point: Point<Local>, radius: f64) -> bool {
    match samples {
        [] => false,
        [sample] => squared_distance(sample.position, point) <= radius * radius,
        _ => samples
            .windows(2)
            .any(|pair| distance_to_segment(point, pair[0].position, pair[1].position) <= radius),
    }
}

fn shape_rect_hit(
    bounds: Rect<Local>,
    point: Point<Local>,
    stroke_width: f64,
    stroke_alpha: f32,
    fill_alpha: f32,
    tolerance: f64,
) -> bool {
    if fill_alpha > 0.0 && expanded_rect_contains(bounds, point, 0.0) {
        return true;
    }
    if stroke_alpha <= 0.0 {
        return false;
    }
    rect_edge_hit_local(bounds, point, stroke_width * 0.5 + tolerance)
}

fn rect_edge_hit_local(rect: Rect<Local>, point: Point<Local>, tolerance: f64) -> bool {
    if !expanded_rect_contains(rect, point, tolerance) {
        return false;
    }
    (point.x - rect.min.x).abs() <= tolerance
        || (point.x - rect.max.x).abs() <= tolerance
        || (point.y - rect.min.y).abs() <= tolerance
        || (point.y - rect.max.y).abs() <= tolerance
}

fn ellipse_hit(
    bounds: Rect<Local>,
    point: Point<Local>,
    stroke_width: f64,
    stroke_alpha: f32,
    fill_alpha: f32,
    tolerance: f64,
) -> bool {
    let center_x = (bounds.min.x + bounds.max.x) * 0.5;
    let center_y = (bounds.min.y + bounds.max.y) * 0.5;
    let radius_x = bounds.width() * 0.5;
    let radius_y = bounds.height() * 0.5;
    let normalized =
        ((point.x - center_x) / radius_x).powi(2) + ((point.y - center_y) / radius_y).powi(2);
    if fill_alpha > 0.0 && normalized <= 1.0 {
        return true;
    }
    if stroke_alpha <= 0.0 {
        return false;
    }
    let padding = stroke_width * 0.5 + tolerance;
    let outer_x = radius_x + padding;
    let outer_y = radius_y + padding;
    let outer =
        ((point.x - center_x) / outer_x).powi(2) + ((point.y - center_y) / outer_y).powi(2) <= 1.0;
    let inner_x = (radius_x - padding).max(0.0);
    let inner_y = (radius_y - padding).max(0.0);
    let inner = inner_x > 0.0
        && inner_y > 0.0
        && ((point.x - center_x) / inner_x).powi(2) + ((point.y - center_y) / inner_y).powi(2)
            < 1.0;
    outer && !inner
}

fn squared_distance<S: crate::geometry::CoordinateSpace>(first: Point<S>, second: Point<S>) -> f64 {
    let dx = first.x - second.x;
    let dy = first.y - second.y;
    dx.mul_add(dx, dy * dy)
}

fn distance_to_segment<S: crate::geometry::CoordinateSpace>(
    point: Point<S>,
    start: Point<S>,
    end: Point<S>,
) -> f64 {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length_squared = dx.mul_add(dx, dy * dy);
    if length_squared <= f64::EPSILON {
        return squared_distance(point, start).sqrt();
    }
    let projection = ((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared;
    let amount = projection.clamp(0.0, 1.0);
    let closest = Point::new(dx.mul_add(amount, start.x), dy.mul_add(amount, start.y));
    squared_distance(point, closest).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{ArrowObject, Rgba, ShapeStyle, StepObject, TextObject};

    fn engine() -> InteractionEngine {
        InteractionEngine::new(InteractionConfig::new(4.0, 1.0, 3.0).unwrap()).unwrap()
    }

    fn document() -> EditorDocument {
        EditorDocument::new(1, 64, 100, 64 * 1024)
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect<GlobalLogical> {
        Rect::from_xywh(x, y, width, height).unwrap()
    }

    fn filled_rectangle(x: f64, y: f64, width: f64, height: f64) -> SceneObject {
        rectangle_with_fill(x, y, width, height, 1.0)
    }

    fn text_prototype(width: f64, height: f64) -> SceneObject {
        SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, width, height).unwrap(),
            SceneObjectPayload::Text(TextObject {
                vertical_alignment: crate::config::VerticalAlignment::Top,
                box_height: None,
                text: "Text".to_owned(),
                font_family: "sans".to_owned(),
                resolved_faces: Vec::new(),
                font_size: 12.0,
                wrap_width: None,
                alignment: crate::TextAlignment::Left,
                weight: crate::TextWeight::Normal,
                color: Rgba::WHITE,
            }),
        )
        .unwrap()
    }

    fn rectangle_with_fill(
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        fill_alpha: f32,
    ) -> SceneObject {
        SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, x, y),
            Rect::from_xywh(0.0, 0.0, width, height).unwrap(),
            SceneObjectPayload::Rectangle(ShapeStyle {
                shape: crate::config::ShapeKind::Rectangle,
                sides: 5.,
                stroke_color: Rgba::RED,
                stroke_width: 1.0,
                fill_color: Rgba {
                    alpha: fill_alpha,
                    ..Rgba::RED
                },
                corner_radius: 0.0,
            }),
        )
        .unwrap()
    }

    fn no_modifiers() -> InteractionModifiers {
        InteractionModifiers::default()
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1.0e-10,
            "{actual} != {expected}"
        );
    }

    fn assert_rect_close(actual: Rect<GlobalLogical>, expected: Rect<GlobalLogical>) {
        assert_close(actual.min.x, expected.min.x);
        assert_close(actual.min.y, expected.min.y);
        assert_close(actual.max.x, expected.max.x);
        assert_close(actual.max.y, expected.max.y);
    }

    #[test]
    fn interaction_config_rejects_invalid_dimensions() {
        assert!(InteractionConfig::new(0.0, 1.0, 3.0).is_err());
        assert!(InteractionConfig::new(4.0, -1.0, 3.0).is_err());
        assert!(InteractionConfig::new(4.0, 1.0, f64::NAN).is_err());
    }

    #[test]
    fn rotation_hits_only_outside_selection_corners_and_preserves_resize_priority() {
        let mut document = document();
        let object = filled_rectangle(100.0, 100.0, 100.0, 100.0);
        let id = document.add_object(object).unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        let engine = engine();
        for point in [
            Point::new(94.0, 94.0),
            Point::new(206.0, 94.0),
            Point::new(206.0, 206.0),
            Point::new(94.0, 206.0),
        ] {
            assert_eq!(
                engine.hit_test(&document, point).unwrap(),
                HitTarget::RotationHandle
            );
        }
        for point in [
            Point::new(105.0, 105.0),
            Point::new(150.0, 94.0),
            Point::new(70.0, 70.0),
        ] {
            assert_ne!(
                engine.hit_test(&document, point).unwrap(),
                HitTarget::RotationHandle
            );
        }
        assert!(matches!(
            engine.hit_test(&document, Point::new(98.0, 98.0)).unwrap(),
            HitTarget::ResizeHandle { .. }
        ));
        document.scene_objects[0].locked = true;
        assert_ne!(
            engine.hit_test(&document, Point::new(94.0, 94.0)).unwrap(),
            HitTarget::RotationHandle
        );
        document.scene_objects[0].locked = false;
        document.scene_objects[0].visible = false;
        assert_ne!(
            engine.hit_test(&document, Point::new(94.0, 94.0)).unwrap(),
            HitTarget::RotationHandle
        );
        document.selection.clear();
        let id = document
            .add_region(rect(100.0, 100.0, 100.0, 100.0))
            .unwrap();
        document.selection.select_region(id, SelectionMode::Replace);
        assert_ne!(
            engine.hit_test(&document, Point::new(94.0, 94.0)).unwrap(),
            HitTarget::RotationHandle
        );
    }

    #[test]
    fn rotation_moves_a_group_around_its_center_as_one_undoable_edit() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        for (x, y) in [(100.0, 100.0), (180.0, 180.0)] {
            let id = document
                .add_object(filled_rectangle(x, y, 20.0, 20.0))
                .unwrap();
            document.selection.select_object(id, SelectionMode::Add);
        }
        let original = document.scene_objects.clone();
        let selection = document.selection.clone();
        let mut engine = engine();
        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(94.0, 94.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::RotatingObjects)
        );
        engine
            .pointer_motion(Point::new(206.0, 94.0), no_modifiers())
            .unwrap();
        assert_eq!(document.scene_objects, original);
        let Some(InteractionPreview::TransformingObjects(transforms)) = engine.preview() else {
            panic!("missing rotation preview")
        };
        for (transform, (x, y)) in transforms.iter().zip([(200.0, 100.0), (120.0, 180.0)]) {
            assert_close(transform.after.xx, 0.0);
            assert_close(transform.after.yx, 1.0);
            assert_close(transform.after.tx, x);
            assert_close(transform.after.ty, y);
        }
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(206.0, 94.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        let rotated = document.scene_objects.clone();
        assert_eq!(document.selection, selection);
        document.undo().unwrap();
        assert_eq!(document.scene_objects, original);
        document.redo().unwrap();
        assert_eq!(document.scene_objects, rotated);
    }

    #[test]
    fn rotation_snap_uses_absolute_single_object_angle_and_toggles_without_drift() {
        let mut document = document();
        // Start with a previously rotated object; its rotation zone follows
        // the drawn corners instead of the axis-aligned bounding rectangle.
        let angle = 20.0_f64.to_radians();
        let mut object = filled_rectangle(100.0, 100.0, 100.0, 60.0);
        object.transform = Affine::new(
            angle.cos(),
            -angle.sin(),
            angle.sin(),
            angle.cos(),
            100.0,
            100.0,
        );
        let anchor = object.transform.transform_point(Point::new(-6.0, -6.0));
        let center = object.transform.transform_point(Point::new(50.0, 30.0));
        let id = document.add_object(object).unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        document.set_active_tool(ToolKind::Rectangle);
        let original = document.scene_objects.clone();
        let mut engine = engine();
        assert_eq!(
            engine.hit_test(&document, anchor).unwrap(),
            HitTarget::RotationHandle
        );
        engine
            .pointer_press(&mut document, anchor, no_modifiers())
            .unwrap();
        let delta = 18.0_f64.to_radians();
        let point = Point::new(
            center.x + (anchor.x - center.x) * delta.cos() - (anchor.y - center.y) * delta.sin(),
            center.y + (anchor.x - center.x) * delta.sin() + (anchor.y - center.y) * delta.cos(),
        );
        for (shift, degrees) in [(false, 38.0_f64), (true, 45.0), (false, 38.0), (true, 45.0)] {
            engine
                .pointer_motion(
                    point,
                    InteractionModifiers {
                        shift,
                        ..no_modifiers()
                    },
                )
                .unwrap();
            let Some(InteractionPreview::TransformingObjects(transforms)) = engine.preview() else {
                panic!("missing preview")
            };
            let transform = transforms[0].after;
            assert_close(transform.yx.atan2(transform.xx), degrees.to_radians());
            let pivot = transform.transform_point(Point::new(50.0, 30.0));
            assert_close(pivot.x, center.x);
            assert_close(pivot.y, center.y);
        }
        assert!(engine.abort_pointer(&mut document));
        assert_eq!(document.scene_objects, original);
        assert_eq!(document.selection.object_ids, vec![id]);
        assert_eq!(engine.phase(), InteractionPhase::Ready);
    }

    #[test]
    fn clicking_or_returning_to_rotation_anchor_does_not_add_history() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let id = document
            .add_object(filled_rectangle(100.0, 100.0, 100.0, 100.0))
            .unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        let mut engine = engine();
        let anchor = Point::new(94.0, 94.0);
        for drag in [false, true] {
            engine
                .pointer_press(&mut document, anchor, no_modifiers())
                .unwrap();
            if drag {
                engine
                    .pointer_motion(Point::new(206.0, 94.0), no_modifiers())
                    .unwrap();
            }
            assert_eq!(
                engine
                    .pointer_release(&mut document, anchor, no_modifiers())
                    .unwrap(),
                InteractionResult::NoChange
            );
        }
        document.undo().unwrap();
        assert!(document.scene_objects.is_empty());
    }

    #[test]
    fn arrow_rotation_snaps_its_visible_direction_from_retained_endpoints() {
        let mut document = document();
        document.set_active_tool(ToolKind::Arrow);
        let angle = 30.0_f64.to_radians();
        let arrow = ArrowObject {
            start: Point::new(0.0, 0.0),
            end: Point::new(100.0 * angle.cos(), 100.0 * angle.sin()),
            stroke_color: Rgba::RED,
            stroke_width: 3.0,
            head_size: 10.0,
            end_color: None,
            end_head_size: None,
            end_stroke_width: 3.0,
            start_head: crate::config::ArrowHead::None,
            end_head: crate::config::ArrowHead::Filled,
        };
        let object = SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, 100.0, 100.0),
            Rect::from_xywh(0.0, 0.0, arrow.end.x, arrow.end.y).unwrap(),
            SceneObjectPayload::Arrow(arrow.clone()),
        )
        .unwrap();
        let corners = crate::selection_geometry::object_selection_outline_points(&object);
        let center = Point::<GlobalLogical>::new(
            corners[0].x.midpoint(corners[2].x),
            corners[0].y.midpoint(corners[2].y),
        );
        let anchor = Point::new(corners[0].x - 6.0, corners[0].y - 6.0);
        let delta = 10.0_f64.to_radians();
        let point = Point::new(
            center.x + (anchor.x - center.x) * delta.cos() - (anchor.y - center.y) * delta.sin(),
            center.y + (anchor.x - center.x) * delta.sin() + (anchor.y - center.y) * delta.cos(),
        );
        let id = document.add_object(object).unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        let mut engine = engine();
        engine
            .pointer_press(&mut document, anchor, no_modifiers())
            .unwrap();
        engine
            .pointer_release(
                &mut document,
                point,
                InteractionModifiers {
                    shift: true,
                    ..no_modifiers()
                },
            )
            .unwrap();
        let object = document.object(id).unwrap();
        let start = object.transform.transform_point(arrow.start);
        let end = object.transform.transform_point(arrow.end);
        assert_close(
            (end.y - start.y).atan2(end.x - start.x),
            std::f64::consts::FRAC_PI_4,
        );
        assert_eq!(object.payload, SceneObjectPayload::Arrow(arrow));
    }

    #[test]
    fn region_creation_is_transient_and_discards_below_minimum() {
        let mut document = document();
        let original = document.add_region(rect(0.0, 0.0, 20.0, 20.0)).unwrap();
        document
            .selection
            .select_region(original, SelectionMode::Replace);
        let selection_before = document.selection.clone();
        let regions_before = document.capture_regions.clone();
        let history_before = document.history_depth();
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(100.0, 100.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::CreatingRegion)
        );
        assert!(document.selection.region_ids.is_empty());
        assert!(
            engine
                .pointer_motion(Point::new(102.0, 102.0), no_modifiers())
                .unwrap()
        );
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);
        assert!(matches!(
            engine.preview(),
            Some(InteractionPreview::CreatingRegion(preview))
                if preview == rect(100.0, 100.0, 2.0, 2.0)
        ));
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(102.0, 102.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureDiscarded
        );
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.selection, selection_before);
        assert_eq!(document.history_depth(), history_before);

        engine
            .pointer_press(&mut document, Point::new(100.0, 100.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(130.0, 140.0), no_modifiers())
            .unwrap();
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(130.0, 140.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(document.capture_regions.len(), 2);
        assert_eq!(
            document.capture_regions[1].rect,
            rect(100.0, 100.0, 30.0, 40.0)
        );
        assert_eq!(
            document.selection.region_ids,
            vec![document.capture_regions[1].id]
        );
        assert_eq!(document.history_depth().0, history_before.0 + 1);
        assert!(document.undo().unwrap());
        assert_eq!(document.capture_regions, regions_before);
    }

    #[test]
    fn multi_region_move_has_one_command_and_abort_has_no_partial_history() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let first = document.add_region(rect(10.0, 10.0, 20.0, 20.0)).unwrap();
        let second = document.add_region(rect(50.0, 10.0, 20.0, 20.0)).unwrap();
        document
            .selection
            .select_region(first, SelectionMode::Replace);
        document.selection.select_region(second, SelectionMode::Add);
        let selection_before = document.selection.clone();
        let regions_before = document.capture_regions.clone();
        let history_before = document.history_depth();
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(20.0, 20.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::MovingRegions)
        );
        engine
            .pointer_motion(Point::new(37.0, 14.0), no_modifiers())
            .unwrap();
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);
        let Some(InteractionPreview::TransformingRegions(transforms)) = engine.preview() else {
            panic!("region motion must expose transforms");
        };
        assert_eq!(transforms.len(), 2);
        assert_eq!(
            transforms[0].after,
            regions_before[0].rect.translated(17.0, -6.0).unwrap()
        );
        assert!(engine.abort_pointer(&mut document));
        assert_eq!(engine.phase(), InteractionPhase::Ready);
        assert_eq!(document.selection, selection_before);
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);

        engine
            .pointer_press(&mut document, Point::new(20.0, 20.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(21.0, 22.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(23.0, 27.0), no_modifiers())
            .unwrap();
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(23.0, 27.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(document.history_depth().0, history_before.0 + 1);
        assert_eq!(
            document.region(first).unwrap().rect,
            regions_before[0].rect.translated(3.0, 7.0).unwrap()
        );
        assert_eq!(
            document.region(second).unwrap().rect,
            regions_before[1].rect.translated(3.0, 7.0).unwrap()
        );
        assert!(document.undo().unwrap());
        assert_eq!(document.capture_regions, regions_before);
    }

    #[test]
    fn region_resize_crosses_both_axes_then_delete_is_undoable() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let region = document.add_region(rect(10.0, 10.0, 20.0, 30.0)).unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        let mut engine = engine();
        let history_before = document.history_depth().0;

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(30.0, 40.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingRegions(
                ResizeHandle::SouthEast
            ))
        );
        engine
            .pointer_motion(Point::new(-100.0, -100.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.phase(),
            InteractionPhase::ResizingRegions(ResizeHandle::NorthWest)
        );
        assert_eq!(
            document.region(region).unwrap().rect,
            rect(10.0, 10.0, 20.0, 30.0)
        );
        engine
            .pointer_release(&mut document, Point::new(-100.0, -100.0), no_modifiers())
            .unwrap();
        assert_rect_close(
            document.region(region).unwrap().rect,
            rect(-100.0, -100.0, 110.0, 110.0),
        );
        assert_eq!(document.history_depth().0, history_before + 1);

        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::Delete, no_modifiers())
                .unwrap(),
            InteractionResult::DocumentChanged
        );
        assert!(document.capture_regions.is_empty());
        assert_eq!(document.history_depth().0, history_before + 2);
        assert!(document.undo().unwrap());
        assert_rect_close(
            document.region(region).unwrap().rect,
            rect(-100.0, -100.0, 110.0, 110.0),
        );
    }

    #[test]
    fn north_west_region_handle_switches_on_each_crossed_axis() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let region = document.add_region(rect(10.0, 10.0, 20.0, 30.0)).unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(10.0, 10.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingRegions(
                ResizeHandle::NorthWest
            ))
        );
        engine
            .pointer_motion(Point::new(35.0, 5.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.phase(),
            InteractionPhase::ResizingRegions(ResizeHandle::NorthEast)
        );
        engine
            .pointer_motion(Point::new(35.0, 45.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.phase(),
            InteractionPhase::ResizingRegions(ResizeHandle::SouthEast)
        );
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(35.0, 45.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(
            document.region(region).unwrap().rect,
            rect(30.0, 40.0, 5.0, 5.0)
        );
    }

    #[test]
    fn multi_region_resize_maps_the_set_with_one_command() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let first = document.add_region(rect(0.0, 0.0, 10.0, 10.0)).unwrap();
        let second = document.add_region(rect(20.0, 0.0, 10.0, 10.0)).unwrap();
        document
            .selection
            .select_region(first, SelectionMode::Replace);
        document.selection.select_region(second, SelectionMode::Add);
        let history_before = document.history_depth().0;
        let mut engine = engine();

        engine
            .pointer_press(&mut document, Point::new(30.0, 10.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(60.0, 20.0), no_modifiers())
            .unwrap();
        assert_eq!(document.history_depth().0, history_before + 1);
        assert_eq!(
            document.region(first).unwrap().rect,
            rect(0.0, 0.0, 20.0, 20.0)
        );
        assert_eq!(
            document.region(second).unwrap().rect,
            rect(40.0, 0.0, 20.0, 20.0)
        );
    }

    #[test]
    fn object_creation_is_retained_inside_or_outside_capture_regions() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        document.set_active_tool(ToolKind::Rectangle);
        let mut engine = engine();
        let history_before = document.history_depth();
        let anchor = Point::new(20.0, 20.0);

        assert_eq!(
            engine
                .pointer_press(&mut document, anchor, no_modifiers())
                .unwrap(),
            InteractionResult::ObjectCreationRequested(ToolKind::Rectangle)
        );
        let prototype = filled_rectangle(0.0, 0.0, 10.0, 10.0);
        engine
            .begin_object_creation(&mut document, anchor, prototype, no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(50.0, 40.0), no_modifiers())
            .unwrap();
        assert!(document.scene_objects.is_empty());
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(50.0, 40.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(document.scene_objects.len(), 1);
        assert_eq!(
            document.scene_objects[0].global_bounds(),
            rect(20.0, 20.0, 30.0, 20.0)
        );
        assert_close(document.scene_objects[0].transform.xx, 1.0);
        assert_close(document.scene_objects[0].transform.yy, 1.0);
        assert_close(document.scene_objects[0].local_bounds.width(), 30.0);
        assert_close(document.scene_objects[0].local_bounds.height(), 20.0);
        assert_eq!(document.history_depth().0, history_before.0 + 1);

        let outside = Point::new(200.0, 200.0);
        assert_eq!(
            engine
                .pointer_press(&mut document, outside, no_modifiers())
                .unwrap(),
            InteractionResult::ObjectCreationRequested(ToolKind::Rectangle)
        );
        engine
            .begin_object_creation(
                &mut document,
                outside,
                filled_rectangle(0.0, 0.0, 10.0, 10.0),
                no_modifiers(),
            )
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(230.0, 220.0), no_modifiers())
            .unwrap();
        assert_eq!(document.scene_objects.len(), 2);
        assert_eq!(
            document.scene_objects[1].global_bounds(),
            rect(200.0, 200.0, 30.0, 20.0)
        );
    }

    #[test]
    fn arrow_drag_preserves_press_to_release_direction() {
        let mut document = document();
        document.set_active_tool(ToolKind::Arrow);
        let mut engine = engine();
        let anchor = Point::new(80.0, 70.0);
        let pointer = Point::new(20.0, 110.0);
        let prototype = SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 48.0, 48.0).unwrap(),
            SceneObjectPayload::Arrow(ArrowObject {
                end_color: None,
                end_head_size: None,
                end_stroke_width: 3.0,
                start_head: crate::config::ArrowHead::None,
                end_head: crate::config::ArrowHead::Filled,
                start: Point::new(0.0, 0.0),
                end: Point::new(48.0, 48.0),
                stroke_color: Rgba::RED,
                stroke_width: 3.0,
                head_size: 10.0,
            }),
        )
        .unwrap();

        assert_eq!(
            engine
                .pointer_press(&mut document, anchor, no_modifiers())
                .unwrap(),
            InteractionResult::ObjectCreationRequested(ToolKind::Arrow)
        );
        engine
            .begin_object_creation(&mut document, anchor, prototype, no_modifiers())
            .unwrap();
        let Some(InteractionPreview::CreatingObject(initial)) = engine.preview() else {
            panic!("arrow press must expose an initial preview");
        };
        let SceneObjectPayload::Arrow(initial_arrow) = &initial.payload else {
            panic!("initial arrow preview must retain its payload kind");
        };
        assert_eq!(
            initial.transform.transform_point(initial_arrow.start),
            anchor
        );
        assert_eq!(initial.transform.transform_point(initial_arrow.end), anchor);
        engine.pointer_motion(pointer, no_modifiers()).unwrap();

        let Some(InteractionPreview::CreatingObject(preview)) = engine.preview() else {
            panic!("arrow drag must expose a preview");
        };
        let SceneObjectPayload::Arrow(arrow) = &preview.payload else {
            panic!("arrow preview must retain its payload kind");
        };
        assert_eq!(preview.transform.transform_point(arrow.start), anchor);
        assert_eq!(preview.transform.transform_point(arrow.end), pointer);

        engine
            .pointer_release(&mut document, pointer, no_modifiers())
            .unwrap();
        let object = &document.scene_objects[0];
        let SceneObjectPayload::Arrow(arrow) = &object.payload else {
            panic!("committed arrow must retain its payload kind");
        };
        assert_eq!(object.transform.transform_point(arrow.start), anchor);
        assert_eq!(object.transform.transform_point(arrow.end), pointer);
    }

    #[test]
    fn shift_arrow_drag_snaps_preview_and_commit_to_45_degrees() {
        let mut document = document();
        document.set_active_tool(ToolKind::Arrow);
        let mut engine = engine();
        let anchor = Point::new(10.0, 10.0);
        let pointer = Point::new(40.0, 30.0);
        let modifiers = InteractionModifiers {
            shift: true,
            ..no_modifiers()
        };
        let prototype = SceneObject::new(
            Affine::<Local, GlobalLogical>::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 48.0, 48.0).unwrap(),
            SceneObjectPayload::Arrow(ArrowObject {
                end_color: None,
                end_head_size: None,
                end_stroke_width: 3.0,
                start_head: crate::config::ArrowHead::None,
                end_head: crate::config::ArrowHead::Filled,
                start: Point::new(0.0, 0.0),
                end: Point::new(48.0, 48.0),
                stroke_color: Rgba::RED,
                stroke_width: 3.0,
                head_size: 10.0,
            }),
        )
        .unwrap();
        engine
            .begin_object_creation(&mut document, anchor, prototype, modifiers)
            .unwrap();
        engine.pointer_motion(pointer, modifiers).unwrap();

        let radius = (30.0_f64.hypot(20.0)) * std::f64::consts::FRAC_1_SQRT_2;
        let expected: Point<GlobalLogical> = Point::new(anchor.x + radius, anchor.y + radius);
        let Some(InteractionPreview::CreatingObject(preview)) = engine.preview() else {
            panic!("arrow drag must expose a preview");
        };
        let SceneObjectPayload::Arrow(arrow) = &preview.payload else {
            panic!("arrow preview must retain its payload kind");
        };
        let preview_endpoint = preview.transform.transform_point(arrow.end);
        assert_close(preview_endpoint.x, expected.x);
        assert_close(preview_endpoint.y, expected.y);

        engine
            .pointer_release(&mut document, pointer, modifiers)
            .unwrap();
        let object = &document.scene_objects[0];
        let SceneObjectPayload::Arrow(arrow) = &object.payload else {
            panic!("committed arrow must retain its payload kind");
        };
        let endpoint = object.transform.transform_point(arrow.end);
        assert_close(endpoint.x, expected.x);
        assert_close(endpoint.y, expected.y);
    }

    #[test]
    fn rectangle_and_ellipse_stay_invisible_and_discard_until_dragging() {
        for tool in [ToolKind::Rectangle, ToolKind::Ellipse] {
            let mut document = document();
            document.set_active_tool(tool);
            let mut engine = engine();
            let anchor = Point::new(40.0, 30.0);
            let mut prototype = filled_rectangle(0.0, 0.0, 48.0, 48.0);
            if tool == ToolKind::Ellipse {
                let SceneObjectPayload::Rectangle(style) = prototype.payload else {
                    unreachable!();
                };
                prototype.payload = SceneObjectPayload::Ellipse(style);
            }

            assert_eq!(
                engine
                    .pointer_press(&mut document, anchor, no_modifiers())
                    .unwrap(),
                InteractionResult::ObjectCreationRequested(tool)
            );
            engine
                .begin_object_creation(&mut document, anchor, prototype.clone(), no_modifiers())
                .unwrap();
            assert!(engine.preview().is_none(), "{tool:?} appeared on press");
            assert_eq!(
                engine
                    .pointer_release(&mut document, Point::new(42.0, 31.0), no_modifiers())
                    .unwrap(),
                InteractionResult::GestureDiscarded
            );
            assert!(document.scene_objects.is_empty(), "{tool:?}");

            engine
                .begin_object_creation(&mut document, anchor, prototype, no_modifiers())
                .unwrap();
            engine
                .pointer_motion(Point::new(70.0, 55.0), no_modifiers())
                .unwrap();
            assert!(matches!(
                engine.preview(),
                Some(InteractionPreview::CreatingObject(_))
            ));
            assert_eq!(
                engine
                    .pointer_release(&mut document, Point::new(70.0, 55.0), no_modifiers())
                    .unwrap(),
                InteractionResult::GestureCommitted
            );
            assert_eq!(document.scene_objects.len(), 1, "{tool:?}");
        }
    }

    #[test]
    fn step_creation_uses_the_semantic_allocator_command() {
        let mut document = EditorDocument::new(5, 64, 100, 64 * 1024);
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        document.set_active_tool(ToolKind::Step);
        let prototype = SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0).unwrap(),
            SceneObjectPayload::Step(StepObject {
                profile: 0,
                start: None,
                label: 999,
                fill_color: Rgba::RED,
                text_color: Rgba::WHITE,
            }),
        )
        .unwrap();
        let prototype_id = prototype.id;
        let history_before = document.history_depth().0;
        let mut engine = engine();

        engine
            .begin_object_creation(
                &mut document,
                Point::new(20.0, 20.0),
                prototype,
                no_modifiers(),
            )
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(20.0, 20.0), no_modifiers())
            .unwrap();
        assert_eq!(document.next_step_number(), 6);
        assert_eq!(document.scene_objects[0].id, prototype_id);
        assert!(matches!(
            document.scene_objects[0].payload,
            SceneObjectPayload::Step(StepObject { label: 5, .. })
        ));
        assert_eq!(
            document.scene_objects[0].global_bounds(),
            rect(15.0, 15.0, 10.0, 10.0)
        );
        assert_eq!(document.history_depth().0, history_before + 1);
        assert!(document.undo().unwrap());
        assert!(document.scene_objects.is_empty());
        assert_eq!(document.next_step_number(), 5);
    }

    fn selected_step() -> (EditorDocument, InteractionEngine, ObjectId) {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let (id, _) = document
            .allocate_step(
                Affine::new(1.0, 0.0, 0.0, 1.0, 20.0, 20.0),
                Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap(),
                Rgba::RED,
                Rgba::WHITE,
            )
            .unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        (document, engine(), id)
    }

    fn step_tip(object: &SceneObject) -> Option<Point<GlobalLogical>> {
        let SceneObjectPayload::Step(step) = &object.payload else {
            panic!("expected step")
        };
        step.start
            .map(|start| object.transform.transform_point(start))
    }

    #[test]
    fn step_pointer_stays_hidden_until_center_handle_is_dragged_and_is_undoable() {
        let (mut document, mut engine, id) = selected_step();
        let before = document.object(id).unwrap().clone();
        let history = document.history_depth();
        let handle = engine.step_start_handle(&document).unwrap();
        assert_eq!(handle, Point::new(30.0, 30.0));
        assert_eq!(
            engine.hit_test(&document, handle).unwrap(),
            HitTarget::StepStartHandle(id)
        );
        engine
            .pointer_press(&mut document, handle, no_modifiers())
            .unwrap();
        engine
            .pointer_release(
                &mut document,
                Point::new(handle.x + 1.0, handle.y + 1.0),
                no_modifiers(),
            )
            .unwrap();
        assert_eq!(document.object(id).unwrap(), &before);
        assert_eq!(document.history_depth(), history);
        assert_eq!(engine.step_start_handle(&document), Some(handle));

        engine
            .pointer_press(&mut document, handle, no_modifiers())
            .unwrap();
        let Some(InteractionPreview::EditingStepStart(preview)) = engine.preview() else {
            panic!("expected step preview")
        };
        assert_eq!(step_tip(preview), None);
        let tip = Point::new(100.0, 70.0);
        engine.pointer_motion(tip, no_modifiers()).unwrap();
        let Some(InteractionPreview::EditingStepStart(preview)) = engine.preview() else {
            panic!("expected step preview")
        };
        assert_eq!(step_tip(preview), Some(tip));
        assert_eq!(preview.transform, before.transform);
        assert_eq!(preview.local_bounds, before.local_bounds);
        assert_eq!(document.object(id).unwrap(), &before);
        engine
            .pointer_release(&mut document, tip, no_modifiers())
            .unwrap();
        let after = document.object(id).unwrap().clone();
        assert_eq!(step_tip(&after), Some(tip));
        assert_eq!(after.global_bounds(), rect(20.0, 20.0, 80.0, 50.0));
        assert_eq!(document.next_step_number(), 2);
        assert_eq!(document.history_depth().0, history.0 + 1);
        document.undo().unwrap();
        assert_eq!(document.object(id).unwrap(), &before);
        assert_eq!(engine.step_start_handle(&document), Some(handle));
        document.redo().unwrap();
        assert_eq!(document.object(id).unwrap(), &after);
        assert_eq!(engine.step_start_handle(&document), Some(tip));
    }

    #[test]
    fn step_start_drag_can_abort_and_retarget_without_moving_the_circle() {
        let (mut document, mut engine, id) = selected_step();
        let before = document.object(id).unwrap().clone();
        let history = document.history_depth();
        let handle = engine.step_start_handle(&document).unwrap();
        engine
            .pointer_press(&mut document, handle, no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(100.0, 70.0), no_modifiers())
            .unwrap();
        assert!(engine.abort_pointer(&mut document));
        assert_eq!(document.object(id).unwrap(), &before);
        assert_eq!(document.history_depth(), history);

        engine
            .pointer_press(&mut document, handle, no_modifiers())
            .unwrap();
        let first_tip = Point::new(100.0, 70.0);
        engine
            .pointer_release(&mut document, first_tip, no_modifiers())
            .unwrap();
        let second_tip = Point::new(-40.0, 10.0);
        engine
            .pointer_press(&mut document, first_tip, no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, second_tip, no_modifiers())
            .unwrap();
        let object = document.object(id).unwrap();
        assert_eq!(step_tip(object), Some(second_tip));
        assert_eq!(object.transform, before.transform);
        assert_eq!(object.local_bounds, before.local_bounds);
        assert_eq!(
            engine.hit_test(&document, Point::new(0.0, 20.0)).unwrap(),
            HitTarget::Object(id)
        );
    }

    #[test]
    fn step_pointer_moves_and_resizes_with_the_circle_and_keeps_existing_handles() {
        let (mut document, mut engine, id) = selected_step();
        let handle = engine.step_start_handle(&document).unwrap();
        engine
            .pointer_press(&mut document, handle, no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(100.0, 70.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.hit_test(&document, Point::new(40.0, 40.0)).unwrap(),
            HitTarget::ResizeHandle {
                kind: SelectionKind::Objects,
                handle: ResizeHandle::SouthEast,
            }
        );
        engine
            .pointer_press(&mut document, Point::new(30.0, 30.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(40.0, 35.0), no_modifiers())
            .unwrap();
        assert_eq!(
            step_tip(document.object(id).unwrap()),
            Some(Point::new(110.0, 75.0))
        );
        engine
            .pointer_press(&mut document, Point::new(50.0, 45.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(70.0, 65.0), no_modifiers())
            .unwrap();
        let resized = document.object(id).unwrap();
        assert_eq!(
            resized
                .transform
                .transform_rect_bounds(resized.local_bounds),
            rect(30.0, 25.0, 40.0, 40.0)
        );
        assert_eq!(step_tip(resized), Some(Point::new(190.0, 125.0)));
        let other = document
            .add_object(filled_rectangle(210.0, 25.0, 20.0, 20.0))
            .unwrap();
        document.selection.select_object(other, SelectionMode::Add);
        assert!(engine.step_start_handle(&document).is_none());
    }

    #[test]
    fn failed_creation_restores_press_selection_without_history() {
        let mut document = EditorDocument::new(1, 64, 0, 64 * 1024);
        let region = document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        document.set_active_tool(ToolKind::Rectangle);
        let selection_before = document.selection.clone();
        let history_before = document.history_depth();
        let mut engine = engine();

        engine
            .begin_object_creation(
                &mut document,
                Point::new(20.0, 20.0),
                filled_rectangle(0.0, 0.0, 10.0, 10.0),
                no_modifiers(),
            )
            .unwrap();
        assert!(document.selection.region_ids.is_empty());
        assert!(matches!(
            engine.pointer_release(&mut document, Point::new(40.0, 40.0), no_modifiers(),),
            Err(CoreError::ResourceLimit {
                resource: "scene_objects",
                ..
            })
        ));
        assert_eq!(engine.phase(), InteractionPhase::Ready);
        assert_eq!(document.selection, selection_before);
        assert!(document.scene_objects.is_empty());
        assert_eq!(document.history_depth(), history_before);
    }

    #[test]
    fn multi_object_move_resize_and_delete_each_commit_one_command() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 200.0, 200.0)).unwrap();
        let first = document
            .add_object(filled_rectangle(10.0, 10.0, 10.0, 10.0))
            .unwrap();
        let second = document
            .add_object(filled_rectangle(40.0, 10.0, 10.0, 10.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document
            .selection
            .select_object(first, SelectionMode::Replace);
        document.selection.select_object(second, SelectionMode::Add);
        let first_before = document.object(first).unwrap().transform;
        let second_before = document.object(second).unwrap().transform;
        let history_before = document.history_depth().0;
        let mut engine = engine();

        engine
            .pointer_press(&mut document, Point::new(15.0, 15.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(16.0, 16.0), no_modifiers())
            .unwrap();
        assert_eq!(document.object(first).unwrap().transform, first_before);
        assert_eq!(document.history_depth().0, history_before);
        engine
            .pointer_release(&mut document, Point::new(18.0, 19.0), no_modifiers())
            .unwrap();
        assert_eq!(document.history_depth().0, history_before + 1);
        assert_close(document.object(first).unwrap().transform.tx, 13.0);
        assert_close(document.object(first).unwrap().transform.ty, 14.0);
        assert_close(document.object(second).unwrap().transform.tx, 43.0);

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(53.0, 24.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::SouthEast
            ))
        );
        engine
            .pointer_release(&mut document, Point::new(73.0, 34.0), no_modifiers())
            .unwrap();
        assert_eq!(document.history_depth().0, history_before + 2);
        assert_eq!(
            document.object(first).unwrap().global_bounds(),
            rect(13.0, 14.0, 15.0, 20.0)
        );
        assert_eq!(
            document.object(second).unwrap().global_bounds(),
            rect(58.0, 14.0, 15.0, 20.0)
        );

        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::Delete, no_modifiers())
                .unwrap(),
            InteractionResult::DocumentChanged
        );
        assert!(document.scene_objects.is_empty());
        assert_eq!(document.history_depth().0, history_before + 3);
        assert!(document.undo().unwrap());
        assert_eq!(document.scene_objects.len(), 2);
        assert_eq!(document.scene_objects[0].id, first);
        assert_eq!(document.scene_objects[1].id, second);
        assert_ne!(document.object(second).unwrap().transform, second_before);
    }

    #[test]
    fn object_side_handle_crosses_and_becomes_its_opposite() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let id = document
            .add_object(filled_rectangle(10.0, 10.0, 20.0, 20.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.select_object(id, SelectionMode::Replace);
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(10.0, 20.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::West
            ))
        );
        engine
            .pointer_motion(Point::new(35.0, 20.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.phase(),
            InteractionPhase::ResizingObjects(ResizeHandle::East)
        );
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(35.0, 20.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(
            document.object(id).unwrap().global_bounds(),
            rect(30.0, 10.0, 5.0, 20.0)
        );
        let transform = document.object(id).unwrap().transform;
        assert_close(transform.xx, -0.25);
        assert_close(transform.yy, 1.0);
        assert_close(transform.tx, 35.0);
        assert_eq!(
            transform.transform_point(Point::new(0.0, 0.0)),
            Point::new(35.0, 10.0)
        );
        assert_eq!(
            transform.transform_point(Point::new(20.0, 20.0)),
            Point::new(30.0, 30.0)
        );
    }

    #[test]
    fn object_corner_crossing_mirrors_both_axes_and_round_trips_history() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let id = document
            .add_object(filled_rectangle(10.0, 10.0, 20.0, 20.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.select_object(id, SelectionMode::Replace);
        let before = document.object(id).unwrap().transform;
        let mut engine = engine();

        engine
            .pointer_press(&mut document, Point::new(10.0, 10.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(35.0, 35.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        let after = document.object(id).unwrap().transform;
        assert_close(after.xx, -0.25);
        assert_close(after.yy, -0.25);
        assert_close(after.tx, 35.0);
        assert_close(after.ty, 35.0);
        assert_eq!(
            after.transform_point(Point::new(0.0, 0.0)),
            Point::new(35.0, 35.0)
        );
        assert_eq!(
            after.transform_point(Point::new(20.0, 20.0)),
            Point::new(30.0, 30.0)
        );

        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap().transform, before);
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap().transform, after);
    }

    #[test]
    fn pointer_resize_press_uses_nearest_handle_and_pointer_delta() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let object = document
            .add_object(filled_rectangle(10.0, 10.0, 20.0, 20.0))
            .unwrap();
        document
            .selection
            .select_object(object, SelectionMode::Replace);
        let history_before = document.history_depth().0;
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_resize_press(&document, Point::new(28.0, 20.0))
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::East
            ))
        );
        engine
            .pointer_motion(Point::new(28.0, 20.0), no_modifiers())
            .unwrap();
        let Some(InteractionPreview::TransformingObjects([preview])) = engine.preview() else {
            panic!("right-button resize must expose one object preview");
        };
        assert_eq!(preview.before, preview.after);
        engine
            .pointer_motion(Point::new(23.0, 25.0), no_modifiers())
            .unwrap();
        assert_eq!(
            document.object(object).unwrap().global_bounds(),
            rect(10.0, 10.0, 20.0, 20.0),
            "right-button resizing must remain transient until release"
        );
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(23.0, 25.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(
            document.object(object).unwrap().global_bounds(),
            rect(10.0, 10.0, 15.0, 20.0),
            "the east handle must move by -5 while ignoring the pointer's +5 vertical motion"
        );
        assert_eq!(document.history_depth().0, history_before + 1);
    }

    #[test]
    fn selection_replace_add_and_toggle_are_deterministic() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let first = document
            .add_object(filled_rectangle(10.0, 10.0, 10.0, 10.0))
            .unwrap();
        let second = document
            .add_object(filled_rectangle(40.0, 10.0, 10.0, 10.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        let mut engine = engine();

        engine
            .pointer_press(&mut document, Point::new(15.0, 15.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(15.0, 15.0), no_modifiers())
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![first]);

        let toggle = InteractionModifiers {
            control: true,
            ..no_modifiers()
        };
        engine
            .pointer_press(&mut document, Point::new(45.0, 15.0), toggle)
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(45.0, 15.0), toggle)
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![first, second]);

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(15.0, 15.0), toggle)
                .unwrap(),
            InteractionResult::SelectionChanged
        );
        assert_eq!(document.selection.object_ids, vec![second]);
        engine
            .pointer_press(&mut document, Point::new(15.0, 15.0), toggle)
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(15.0, 15.0), toggle)
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![second, first]);
    }

    #[test]
    fn hit_order_is_handle_selected_object_selected_region_then_z_order() {
        let mut document = document();
        let bottom_region = document.add_region(rect(0.0, 0.0, 50.0, 50.0)).unwrap();
        let top_region = document.add_region(rect(10.0, 10.0, 50.0, 50.0)).unwrap();
        let bottom_object = document
            .add_object(filled_rectangle(0.0, 0.0, 40.0, 40.0))
            .unwrap();
        let top_object = document
            .add_object(filled_rectangle(10.0, 10.0, 40.0, 40.0))
            .unwrap();
        let engine = engine();

        assert_eq!(
            engine.hit_test(&document, Point::new(20.0, 20.0)).unwrap(),
            HitTarget::Object(top_object)
        );
        document
            .selection
            .select_object(bottom_object, SelectionMode::Replace);
        assert_eq!(
            engine.hit_test(&document, Point::new(20.0, 20.0)).unwrap(),
            HitTarget::Object(bottom_object)
        );
        assert_eq!(
            engine.hit_test(&document, Point::new(40.0, 40.0)).unwrap(),
            HitTarget::ResizeHandle {
                kind: SelectionKind::Objects,
                handle: ResizeHandle::SouthEast,
            }
        );

        document
            .selection
            .select_region(bottom_region, SelectionMode::Replace);
        assert_eq!(
            engine.hit_test(&document, Point::new(0.0, 17.0)).unwrap(),
            HitTarget::Region(bottom_region)
        );
        assert_eq!(
            engine.hit_test(&document, Point::new(0.0, 0.0)).unwrap(),
            HitTarget::ResizeHandle {
                kind: SelectionKind::Regions,
                handle: ResizeHandle::NorthWest,
            }
        );

        document.selection.clear();
        for object in &mut document.scene_objects {
            object.visible = false;
        }
        assert_eq!(
            engine.hit_test(&document, Point::new(20.0, 20.0)).unwrap(),
            HitTarget::Region(top_region)
        );
    }

    #[test]
    fn selected_arrow_exposes_only_its_two_endpoint_handles() {
        let mut document = document();
        document.set_active_tool(ToolKind::Pointer);
        let arrow = SceneObject::new(
            Affine::new(1.0, 0.0, 0.0, 1.0, 10.0, 20.0),
            Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap(),
            SceneObjectPayload::Arrow(ArrowObject {
                end_color: None,
                end_head_size: None,
                end_stroke_width: 3.0,
                start_head: crate::config::ArrowHead::None,
                end_head: crate::config::ArrowHead::Filled,
                start: Point::new(0.0, 0.0),
                end: Point::new(40.0, 20.0),
                stroke_color: Rgba::RED,
                stroke_width: 3.0,
                head_size: 10.0,
            }),
        )
        .unwrap();
        let id = document.add_object(arrow).unwrap();
        document.selection.select_object(id, SelectionMode::Replace);
        let mut engine = engine();

        assert_eq!(
            engine.hit_test(&document, Point::new(10.0, 20.0)).unwrap(),
            HitTarget::ResizeHandle {
                kind: SelectionKind::Objects,
                handle: ResizeHandle::NorthWest,
            }
        );
        assert_eq!(
            engine.hit_test(&document, Point::new(50.0, 40.0)).unwrap(),
            HitTarget::ResizeHandle {
                kind: SelectionKind::Objects,
                handle: ResizeHandle::SouthEast,
            }
        );
        assert!(
            !matches!(
                engine.hit_test(&document, Point::new(30.0, 20.0)).unwrap(),
                HitTarget::ResizeHandle { .. }
            ),
            "the old top-center resize handle must no longer be active"
        );

        engine
            .pointer_press(&mut document, Point::new(10.0, 20.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(70.0, 50.0), no_modifiers())
            .unwrap();
        let object = document.object(id).unwrap();
        let SceneObjectPayload::Arrow(arrow) = &object.payload else {
            panic!("selected object must remain an arrow");
        };
        assert_eq!(
            object.transform.transform_point(arrow.start),
            Point::new(70.0, 50.0),
            "the dragged start must cross and reverse past the fixed end"
        );
        assert_eq!(
            object.transform.transform_point(arrow.end),
            Point::new(50.0, 40.0)
        );
    }

    #[test]
    fn semantic_object_hit_testing_uses_configured_slop() {
        let mut document = document();
        let region = document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let object = document
            .add_object(rectangle_with_fill(10.0, 10.0, 20.0, 20.0, 0.0))
            .unwrap();
        let with_slop =
            InteractionEngine::new(InteractionConfig::new(4.0, 2.0, 3.0).unwrap()).unwrap();
        let without_slop =
            InteractionEngine::new(InteractionConfig::new(4.0, 0.0, 3.0).unwrap()).unwrap();

        assert_eq!(
            with_slop
                .hit_test(&document, Point::new(8.5, 20.0))
                .unwrap(),
            HitTarget::Object(object)
        );
        assert_eq!(
            without_slop
                .hit_test(&document, Point::new(8.5, 20.0))
                .unwrap(),
            HitTarget::Region(region)
        );
        assert_eq!(
            with_slop
                .hit_test(&document, Point::new(20.0, 20.0))
                .unwrap(),
            HitTarget::Region(region),
            "an unfilled rectangle interior is not a semantic hit"
        );
    }

    #[test]
    fn keyboard_nudges_are_logical_and_escape_is_a_hard_cancel() {
        let mut document = document();
        let region = document.add_region(rect(-20.0, 5.0, 20.0, 20.0)).unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        let mut engine = engine();

        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::ArrowRight, no_modifiers())
                .unwrap(),
            InteractionResult::DocumentChanged
        );
        assert_eq!(
            document.region(region).unwrap().rect,
            rect(-19.0, 5.0, 20.0, 20.0)
        );
        let accelerated = InteractionModifiers {
            shift: true,
            ..no_modifiers()
        };
        engine
            .key_press(&mut document, EditorKey::ArrowDown, accelerated)
            .unwrap();
        assert_eq!(
            document.region(region).unwrap().rect,
            rect(-19.0, 15.0, 20.0, 20.0)
        );

        let before_escape = document.capture_regions.clone();
        let selection_before = document.selection.clone();
        let history_before = document.history_depth();
        engine
            .pointer_press(&mut document, Point::new(-10.0, 25.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(100.0, 100.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::Escape, no_modifiers())
                .unwrap(),
            InteractionResult::CancelCapture
        );
        assert_eq!(engine.phase(), InteractionPhase::Ready);
        assert_eq!(document.capture_regions, before_escape);
        assert_eq!(document.selection, selection_before);
        assert_eq!(document.history_depth(), history_before);
    }

    #[test]
    fn enter_is_disabled_without_regions_and_finalizes_after_a_region_commit() {
        let mut document = document();
        let mut engine = engine();
        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::Enter, no_modifiers())
                .unwrap(),
            InteractionResult::EnterDisabledNoRegions
        );

        engine
            .pointer_press(&mut document, Point::new(-5.0, -5.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(5.0, 5.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine
                .key_press(&mut document, EditorKey::Enter, no_modifiers())
                .unwrap(),
            InteractionResult::FinalizeCopy
        );
        assert_eq!(document.capture_regions.len(), 1);
        assert_eq!(
            document.capture_regions[0].rect,
            rect(-5.0, -5.0, 10.0, 10.0)
        );
        assert_eq!(engine.phase(), InteractionPhase::Ready);
    }

    #[test]
    fn object_nudge_uses_one_ten_or_one_hundred_global_logical_pixels() {
        let mut document = document();
        let object = document
            .add_object(filled_rectangle(-50.0, 25.0, 10.0, 10.0))
            .unwrap();
        document
            .selection
            .select_object(object, SelectionMode::Replace);
        let mut engine = engine();

        engine
            .key_press(&mut document, EditorKey::ArrowLeft, no_modifiers())
            .unwrap();
        assert_close(document.object(object).unwrap().transform.tx, -51.0);
        engine
            .key_press(
                &mut document,
                EditorKey::ArrowUp,
                InteractionModifiers {
                    shift: true,
                    ..no_modifiers()
                },
            )
            .unwrap();
        assert_close(document.object(object).unwrap().transform.tx, -51.0);
        assert_close(document.object(object).unwrap().transform.ty, 15.0);
        engine
            .key_press(
                &mut document,
                EditorKey::ArrowRight,
                InteractionModifiers {
                    control: true,
                    ..no_modifiers()
                },
            )
            .unwrap();
        assert_close(document.object(object).unwrap().transform.tx, 49.0);
        assert_close(document.object(object).unwrap().transform.ty, 15.0);
    }

    #[test]
    fn pointer_marquee_is_transient_object_only_and_honors_modifiers() {
        let mut document = document();
        let region = document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let first = document
            .add_object(filled_rectangle(10.0, 10.0, 10.0, 10.0))
            .unwrap();
        let second = document
            .add_object(filled_rectangle(40.0, 10.0, 10.0, 10.0))
            .unwrap();
        let outside = document
            .add_object(filled_rectangle(80.0, 80.0, 10.0, 10.0))
            .unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        document.set_active_tool(ToolKind::Pointer);
        let regions_before = document.capture_regions.clone();
        let history_before = document.history_depth();
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(-10.0, -10.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::SelectingObjects)
        );
        engine
            .pointer_motion(Point::new(65.0, 35.0), no_modifiers())
            .unwrap();
        assert!(matches!(
            engine.preview(),
            Some(InteractionPreview::SelectingObjects(preview))
                if preview == rect(-10.0, -10.0, 75.0, 45.0)
        ));
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(65.0, 35.0), no_modifiers())
                .unwrap(),
            InteractionResult::SelectionChanged
        );
        assert_eq!(document.selection.object_ids, vec![first, second]);
        assert!(document.selection.region_ids.is_empty());
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);

        let toggle_add = InteractionModifiers {
            control: true,
            ..no_modifiers()
        };
        engine
            .pointer_press(&mut document, Point::new(110.0, 110.0), toggle_add)
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(75.0, 70.0), toggle_add)
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![first, second, outside]);

        let toggle = InteractionModifiers {
            control: true,
            ..no_modifiers()
        };
        engine
            .pointer_press(&mut document, Point::new(35.0, -10.0), toggle)
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(55.0, 30.0), toggle)
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![first, outside]);
        assert_eq!(document.history_depth(), history_before);
    }

    #[test]
    fn unselected_region_interior_disambiguates_click_jitter_from_object_marquee() {
        let mut document = document();
        let region = document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let object = document
            .add_object(filled_rectangle(10.0, 10.0, 10.0, 10.0))
            .unwrap();
        document
            .selection
            .select_region(region, SelectionMode::Replace);
        document.set_active_tool(ToolKind::Pointer);
        let regions_before = document.capture_regions.clone();
        let history_before = document.history_depth();
        let toggle = InteractionModifiers {
            control: true,
            ..no_modifiers()
        };
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(80.0, 80.0), toggle)
                .unwrap(),
            InteractionResult::SelectionChanged
        );
        assert!(document.selection.region_ids.is_empty());

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(80.0, 80.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::SelectingObjects)
        );
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(82.0, 81.0), no_modifiers())
                .unwrap(),
            InteractionResult::SelectionChanged
        );
        assert_eq!(document.selection.region_ids, vec![region]);
        assert!(document.selection.object_ids.is_empty());

        engine
            .pointer_press(&mut document, Point::new(80.0, 80.0), toggle)
            .unwrap();
        assert!(document.selection.region_ids.is_empty());
        engine
            .pointer_press(&mut document, Point::new(70.0, 70.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(5.0, 5.0), no_modifiers())
            .unwrap();
        assert_eq!(document.selection.object_ids, vec![object]);
        assert!(document.selection.region_ids.is_empty());
        assert_eq!(document.capture_regions, regions_before);
        assert_eq!(document.history_depth(), history_before);
    }

    #[test]
    fn text_click_jitter_is_auto_width_and_drag_sets_undistorted_wrap_width() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 200.0, 200.0)).unwrap();
        document.set_active_tool(ToolKind::Text);
        let mut engine = engine();

        engine
            .begin_object_creation(
                &mut document,
                Point::new(10.0, 10.0),
                text_prototype(96.0, 18.0),
                no_modifiers(),
            )
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(12.0, 11.0), no_modifiers())
            .unwrap();
        let clicked = &document.scene_objects[0];
        assert_eq!(clicked.global_bounds(), rect(10.0, 10.0, 96.0, 18.0));
        assert_close(clicked.transform.xx, 1.0);
        assert_close(clicked.transform.yy, 1.0);
        assert!(matches!(
            &clicked.payload,
            SceneObjectPayload::Text(text) if text.wrap_width.is_none()
        ));

        engine
            .begin_object_creation(
                &mut document,
                Point::new(10.0, 40.0),
                text_prototype(96.0, 18.0),
                no_modifiers(),
            )
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(70.0, 100.0), no_modifiers())
            .unwrap();
        let dragged = &document.scene_objects[1];
        assert_eq!(dragged.global_bounds(), rect(10.0, 40.0, 60.0, 60.0));
        assert_close(dragged.transform.xx, 1.0);
        assert_close(dragged.transform.yy, 1.0);
        assert!(matches!(
            &dragged.payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(60.0)
        ));
    }

    #[test]
    fn text_horizontal_handle_reflows_payload_and_bounds_without_scaling() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 200.0, 200.0)).unwrap();
        let id = document.add_object(text_prototype(96.0, 18.0)).unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.select_object(id, SelectionMode::Replace);
        let before = document.object(id).unwrap().clone();
        let history_before = document.history_depth().0;
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(96.0, 9.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::East
            ))
        );
        engine
            .pointer_motion(Point::new(48.0, 9.0), no_modifiers())
            .unwrap();
        let InteractionPreview::ReflowingText(preview) = engine.preview().unwrap() else {
            panic!("expected text reflow preview");
        };
        assert_eq!(preview.transform, before.transform);
        assert_close(preview.local_bounds.width(), 48.0);
        assert!(matches!(
            &preview.payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(48.0)
        ));

        assert!(
            engine
                .resolve_text_reflow(54.0, vec!["PinnedFace-Regular".to_owned()])
                .unwrap()
        );
        assert_eq!(
            engine.commit_pointer_preview(&mut document).unwrap(),
            InteractionResult::GestureCommitted
        );
        let after = document.object(id).unwrap();
        assert_eq!(after.transform, before.transform);
        assert_eq!(
            after.local_bounds,
            Rect::from_xywh(0.0, 0.0, 48.0, 54.0).unwrap()
        );
        assert!(matches!(
            &after.payload,
            SceneObjectPayload::Text(text)
                if text.wrap_width == Some(48.0)
                    && text.resolved_faces == ["PinnedFace-Regular"]
        ));
        assert_eq!(document.history_depth().0, history_before + 1);
        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &before);
        assert!(document.redo().unwrap());
        assert_close(document.object(id).unwrap().local_bounds.width(), 48.0);
    }

    #[test]
    fn text_side_handle_reflows_beyond_the_opposite_edge() {
        let mut document = document();
        document
            .add_region(rect(-100.0, 0.0, 300.0, 200.0))
            .unwrap();
        let id = document.add_object(text_prototype(96.0, 18.0)).unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.select_object(id, SelectionMode::Replace);
        let before = document.object(id).unwrap().clone();
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(96.0, 9.0), no_modifiers())
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::East
            ))
        );
        engine
            .pointer_motion(Point::new(-20.0, 9.0), no_modifiers())
            .unwrap();
        assert_eq!(
            engine.phase(),
            InteractionPhase::ResizingObjects(ResizeHandle::West)
        );
        let InteractionPreview::ReflowingText(preview) = engine.preview().unwrap() else {
            panic!("expected text reflow preview");
        };
        assert_eq!(
            preview.local_bounds,
            Rect::<Local>::from_xywh(0.0, 0.0, 20.0, 18.0).unwrap()
        );
        assert_close(preview.transform.xx, -1.0);
        assert_close(preview.transform.tx, 0.0);
        assert_eq!(preview.global_bounds(), rect(-20.0, 0.0, 20.0, 18.0));
        assert!(matches!(
            &preview.payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(20.0)
        ));
        assert!(engine.resolve_text_reflow(36.0, Vec::new()).unwrap());
        assert_eq!(
            engine.commit_pointer_preview(&mut document).unwrap(),
            InteractionResult::GestureCommitted
        );
        let after = document.object(id).unwrap().clone();
        assert_close(after.transform.xx, -1.0);
        assert_eq!(after.global_bounds(), rect(-20.0, 0.0, 20.0, 36.0));
        assert!(document.undo().unwrap());
        assert_eq!(document.object(id).unwrap(), &before);
        assert!(document.redo().unwrap());
        assert_eq!(document.object(id).unwrap(), &after);
    }

    #[test]
    fn text_corner_handle_preserves_font_aspect_ratio() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 400.0, 400.0)).unwrap();
        let id = document.add_object(text_prototype(96.0, 18.0)).unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.select_object(id, SelectionMode::Replace);
        let mut engine = engine();

        engine
            .pointer_press(&mut document, Point::new(96.0, 18.0), no_modifiers())
            .unwrap();
        engine
            .pointer_release(&mut document, Point::new(120.0, 60.0), no_modifiers())
            .unwrap();
        let transform = document.object(id).unwrap().transform;
        assert_close(transform.xx, transform.yy);
    }

    #[test]
    fn alt_object_handle_click_cycles_but_drag_resizes_from_center() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let bottom = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        let top = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document
            .selection
            .select_object(top, SelectionMode::Replace);
        let alt = InteractionModifiers {
            alt: true,
            ..no_modifiers()
        };
        let history_before = document.history_depth();
        let top_before = document.object(top).unwrap().transform;
        let mut engine = engine();

        assert_eq!(
            engine
                .pointer_press(&mut document, Point::new(40.0, 40.0), alt)
                .unwrap(),
            InteractionResult::GestureStarted(InteractionPhase::ResizingObjects(
                ResizeHandle::SouthEast
            ))
        );
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(42.0, 41.0), alt)
                .unwrap(),
            InteractionResult::SelectionChanged
        );
        assert_eq!(document.selection.object_ids, vec![bottom]);
        assert_eq!(document.object(top).unwrap().transform, top_before);
        assert_eq!(document.history_depth(), history_before);

        document
            .selection
            .select_object(top, SelectionMode::Replace);
        engine
            .pointer_press(&mut document, Point::new(40.0, 40.0), alt)
            .unwrap();
        assert_eq!(
            engine
                .pointer_release(&mut document, Point::new(50.0, 50.0), alt)
                .unwrap(),
            InteractionResult::GestureCommitted
        );
        assert_eq!(document.selection.object_ids, vec![top]);
        let resized = document.object(top).unwrap().global_bounds();
        assert_close(resized.min.x, 0.0);
        assert_close(resized.min.y, 0.0);
        assert_close(resized.width(), 50.0);
        assert_close(resized.height(), 50.0);
        assert_eq!(
            document.object(bottom).unwrap().global_bounds(),
            rect(10.0, 10.0, 30.0, 30.0)
        );
        assert_eq!(document.history_depth().0, history_before.0 + 1);
    }

    #[test]
    fn drag_threshold_stays_latched_after_returning_to_the_anchor() {
        let mut document = document();
        let region = document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let bottom = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        let top = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        document.selection.clear();
        let mut engine = engine();

        let region_anchor = Point::new(80.0, 80.0);
        engine
            .pointer_press(&mut document, region_anchor, no_modifiers())
            .unwrap();
        engine
            .pointer_motion(Point::new(70.0, 70.0), no_modifiers())
            .unwrap();
        engine
            .pointer_motion(region_anchor, no_modifiers())
            .unwrap();
        assert_eq!(
            engine
                .pointer_release(&mut document, region_anchor, no_modifiers())
                .unwrap(),
            InteractionResult::NoChange
        );
        assert!(!document.selection.region_ids.contains(&region));

        document
            .selection
            .select_object(top, SelectionMode::Replace);
        let alt = InteractionModifiers {
            alt: true,
            ..no_modifiers()
        };
        let handle = Point::new(40.0, 40.0);
        let history_before = document.history_depth();
        engine.pointer_press(&mut document, handle, alt).unwrap();
        engine.pointer_motion(Point::new(50.0, 50.0), alt).unwrap();
        engine.pointer_motion(handle, alt).unwrap();
        assert_eq!(
            engine.pointer_release(&mut document, handle, alt).unwrap(),
            InteractionResult::NoChange
        );
        assert_eq!(document.selection.object_ids, vec![top]);
        assert_ne!(document.selection.object_ids, vec![bottom]);
        assert_eq!(document.history_depth(), history_before);

        document.set_active_tool(ToolKind::Text);
        let text_anchor = Point::new(60.0, 60.0);
        engine
            .begin_object_creation(
                &mut document,
                text_anchor,
                text_prototype(96.0, 18.0),
                no_modifiers(),
            )
            .unwrap();
        engine
            .pointer_motion(Point::new(75.0, 60.0), no_modifiers())
            .unwrap();
        engine.pointer_motion(text_anchor, no_modifiers()).unwrap();
        engine
            .pointer_release(&mut document, text_anchor, no_modifiers())
            .unwrap();
        assert!(matches!(
            &document.scene_objects.last().unwrap().payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(MINIMUM_OBJECT_SIZE)
        ));
    }

    #[test]
    fn pointer_alt_click_cycles_overlap_from_top_to_bottom() {
        let mut document = document();
        document.add_region(rect(0.0, 0.0, 100.0, 100.0)).unwrap();
        let bottom = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        let top = document
            .add_object(filled_rectangle(10.0, 10.0, 30.0, 30.0))
            .unwrap();
        document.set_active_tool(ToolKind::Pointer);
        let alt = InteractionModifiers {
            alt: true,
            ..no_modifiers()
        };
        let history_before = document.history_depth();
        let mut engine = engine();

        for expected in [top, bottom, top] {
            assert_eq!(
                engine
                    .pointer_press(&mut document, Point::new(25.0, 25.0), alt)
                    .unwrap(),
                InteractionResult::SelectionChanged
            );
            assert_eq!(document.selection.object_ids, vec![expected]);
            assert_eq!(engine.phase(), InteractionPhase::Ready);
        }
        assert_eq!(document.history_depth(), history_before);
    }
}
