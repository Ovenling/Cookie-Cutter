use std::{fmt, mem::size_of};

use cookie_cutter_core::{
    Affine, EditorDocument, EditorKey, GlobalLogical, InteractionEngine, InteractionModifiers,
    InteractionPreview, InteractionResult, Local, ObjectId, Point, Rect, RegionId, RegionTransform,
    SceneObject, TextEditSession, ToolKind, ZOrderDirection,
    config::{Config, HexColor, StrokeCap, ToolDefaults},
    fallback_text_bounds,
    scene::{
        ArrowObject, BrushObject, CapStyle, CaptureRegion, PencilObject, Rgba, SceneObjectPayload,
        Selection, SelectionMode, ShapeStyle, StepObject, StrokeSample, TextObject,
    },
    snap_line_endpoint_45,
};
use cookie_cutter_render::{TextCaretAffinity, TextCaretPosition, hit_test_text, measure_text};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(all(test, unix))]
#[path = "controller/performance.rs"]
mod performance;

#[cfg(all(test, unix))]
#[path = "controller/metadata_tests.rs"]
mod metadata_tests;

use super::{
    EditorFinalizeAction, EditorRuntimeError,
    toolbar::{ToolbarItem, ToolbarVisualState},
};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum ControllerAction {
    None,
    ToolbarRedraw,
    StrokeCommitted(ActiveStrokePreview),
    GeometryCommitted(SceneObject),
    RedrawBounds(Rect<GlobalLogical>),
    Redraw,
    MetadataRedraw,
    Instruction,
    Cancel,
    Finalize(EditorFinalizeAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PointerOwner {
    #[default]
    None,
    Canvas,
    Toolbar(ToolbarItem),
}

#[derive(Debug)]
pub(super) struct EditorController {
    document: EditorDocument,
    implicit_capture_regions: Vec<Rect<GlobalLogical>>,
    select_all_screens_by_default: bool,
    region_targets: Vec<cookie_cutter_editor_protocol::RegionTarget>,
    region_click: Option<(Point<GlobalLogical>, Rect<GlobalLogical>)>,
    region_extension_click: Option<(Point<GlobalLogical>, RegionId, Rect<GlobalLogical>)>,
    interaction: InteractionEngine,
    tool_defaults: ToolDefaults,
    tool_config: cookie_cutter_core::config::EditorConfig,
    maximum_text_bytes: usize,
    modifiers: InteractionModifiers,
    pointer_owner: PointerOwner,
    hovered_toolbar: Option<ToolbarItem>,
    pressed_toolbar: Option<ToolbarItem>,
    text_editing: Option<TextEditing>,
    stroke_creation: Option<StrokeCreation>,
    clipboard: EditorClipboard,
}

#[derive(Default)]
struct EditorClipboard {
    objects: Vec<SceneObject>,
    paste_count: u32,
}

impl fmt::Debug for EditorClipboard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EditorClipboard")
            .field("object_count", &self.objects.len())
            .field("paste_count", &self.paste_count)
            .finish()
    }
}

#[derive(Debug)]
struct TextEditing {
    session: TextEditSession,
    placeholder_pristine: bool,
    caret: TextCaretPosition,
}

/// Non-exported editor-only geometry painted after the retained scene.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct EditorChrome {
    pub(super) object_marquee: Option<Rect<GlobalLogical>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ActiveStrokePreview {
    pub(super) from: Point<GlobalLogical>,
    pub(super) to: Point<GlobalLogical>,
    pub(super) width: f64,
    pub(super) hardness: f64,
    pub(super) color: Rgba,
}

#[derive(Debug, Clone)]
struct StrokeCreation {
    object: SceneObject,
    anchor: Point<GlobalLogical>,
    last_point: Point<GlobalLogical>,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    selection_before: Selection,
    selection_mode: SelectionMode,
}

const DEFAULT_DRAG_SIZE: f64 = 48.0;
const PASTE_OFFSET: f64 = 10.0;
const TEXT_PLACEHOLDER: &str = "Text";
// Keep both the retained document and its redraw clone small even under hostile input rates.
use cookie_cutter_editor_protocol::scene_delta::MAX_FREEHAND_SAMPLES;
const MAX_FREEHAND_SAMPLE_BYTES: usize = 256 * 1_024;
const FREEHAND_COALESCE_DISTANCE_SQUARED: f64 = 0.25;

const _: () =
    assert!(MAX_FREEHAND_SAMPLES <= MAX_FREEHAND_SAMPLE_BYTES / size_of::<StrokeSample>());

impl EditorController {
    #[cfg(test)]
    pub(super) fn new(config: &Config) -> Result<Self, EditorRuntimeError> {
        Self::new_with_capture_regions(config, Vec::new())
    }

    pub(super) fn new_with_capture_regions(
        config: &Config,
        implicit_capture_regions: Vec<Rect<GlobalLogical>>,
    ) -> Result<Self, EditorRuntimeError> {
        for region in &implicit_capture_regions {
            region
                .min
                .validate()
                .map_err(EditorRuntimeError::Interaction)?;
            region
                .max
                .validate()
                .map_err(EditorRuntimeError::Interaction)?;
            if region.is_empty() {
                return Err(EditorRuntimeError::Interaction(
                    cookie_cutter_core::CoreError::InvalidGeometry(
                        "implicit capture region must be non-empty",
                    ),
                ));
            }
        }
        Ok(Self {
            document: EditorDocument::from_config(config)?,
            implicit_capture_regions,
            select_all_screens_by_default: config.capture.select_all_screens_by_default,
            region_targets: Vec::new(),
            region_click: None,
            region_extension_click: None,
            interaction: InteractionEngine::from_config(config)?,
            tool_defaults: config.tools.clone(),
            tool_config: config.editor.clone(),
            maximum_text_bytes: config.limits.maximum_text_bytes,
            modifiers: InteractionModifiers::default(),
            pointer_owner: PointerOwner::None,
            hovered_toolbar: None,
            pressed_toolbar: None,
            text_editing: None,
            stroke_creation: None,
            clipboard: EditorClipboard::default(),
        })
    }

    pub(super) fn pointer_press(
        &mut self,
        point: Point<GlobalLogical>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        point.validate().map_err(EditorRuntimeError::Interaction)?;
        if self.document.active_tool == ToolKind::Region
            && self.modifiers.shift
            && let Some(target) = cookie_cutter_editor_protocol::region_target_at_with_sections(
                &self.region_targets,
                &self.implicit_capture_regions,
                point,
                !self.modifiers.alt,
            )
            && let Some((id, bounds)) = cookie_cutter_editor_protocol::region_extension(
                &self.document.capture_regions,
                &self.document.selection.region_ids,
                target,
            )
        {
            self.region_extension_click = Some((point, id, bounds));
            return Ok(ControllerAction::Redraw);
        }
        let result = self
            .interaction
            .pointer_press(&mut self.document, point, self.modifiers)
            .map_err(EditorRuntimeError::Interaction)?;
        self.region_click = if matches!(
            self.interaction.preview(),
            Some(InteractionPreview::CreatingRegion(_))
        ) {
            cookie_cutter_editor_protocol::region_target_at_with_sections(
                &self.region_targets,
                &self.implicit_capture_regions,
                point,
                !self.modifiers.alt,
            )
            .map(|region| (point, region))
        } else {
            None
        };
        if let InteractionResult::ObjectCreationRequested(tool) = result {
            let prototype = build_tool_prototype(tool, &self.tool_defaults, &self.document, point)?;
            if is_freehand_tool(tool) {
                let selection_before = self.document.selection.clone();
                let selection_mode = selection_mode(self.modifiers);
                if selection_mode == SelectionMode::Replace {
                    self.document.selection.clear();
                }
                let creation =
                    StrokeCreation::new(prototype, point, selection_before.clone(), selection_mode);
                let creation = match creation {
                    Ok(creation) => creation,
                    Err(error) => {
                        self.document.selection = selection_before;
                        return Err(error);
                    }
                };
                self.stroke_creation = Some(creation);
                return Ok(ControllerAction::Redraw);
            }
            let result = self
                .interaction
                .begin_object_creation(&mut self.document, point, prototype, self.modifiers)
                .map_err(EditorRuntimeError::Interaction)?;
            if tool == ToolKind::Arrow && !text_changed {
                return Ok(ControllerAction::None);
            }
            return Ok(redraw_if_changed(
                action_for_interaction(result),
                text_changed,
            ));
        }
        Ok(redraw_if_changed(
            action_for_interaction(result),
            text_changed,
        ))
    }

    pub(super) fn route_pointer_press(
        &mut self,
        point: Point<GlobalLogical>,
        toolbar_item: Option<ToolbarItem>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if let Some(item) = toolbar_item {
            self.pointer_owner = PointerOwner::Toolbar(item);
            self.hovered_toolbar = Some(item);
            self.pressed_toolbar = Some(item);
            return Ok(ControllerAction::ToolbarRedraw);
        }
        let hover_changed = self.set_toolbar_hover(None);
        self.pointer_owner = PointerOwner::Canvas;
        if let Some((object_id, placeholder_pristine)) = self
            .text_editing
            .as_ref()
            .map(|editing| (editing.session.object_id(), editing.placeholder_pristine))
            && self
                .interaction
                .topmost_object_hit(&self.document, point)
                .map_err(EditorRuntimeError::Interaction)?
                == Some(object_id)
        {
            let object = self
                .document
                .object(object_id)
                .map_err(EditorRuntimeError::Interaction)?
                .clone();
            let caret = self.text_hit_position(&object, point, placeholder_pristine)?;
            let Some(editing) = self.text_editing.as_mut() else {
                return Err(EditorRuntimeError::Interaction(
                    cookie_cutter_core::CoreError::InvalidCommand(
                        "text edit session ended during pointer routing",
                    ),
                ));
            };
            editing.caret = caret;
            return Ok(redraw_if_changed(ControllerAction::Redraw, hover_changed));
        }
        let action = self.pointer_press(point)?;
        Ok(redraw_if_changed(action, hover_changed))
    }

    /// Routes a compositor-confirmed double click. Only a text annotation is
    /// consumed specially; every other target falls back to the ordinary
    /// pointer-press path.
    pub(super) fn route_pointer_double_click(
        &mut self,
        point: Point<GlobalLogical>,
        toolbar_item: Option<ToolbarItem>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if toolbar_item.is_some()
            || !(self.document.active_tool == ToolKind::Pointer
                || self.document.active_tool.creates_scene_object())
        {
            return self.route_pointer_press(point, toolbar_item);
        }
        let target = self
            .interaction
            .topmost_object_hit(&self.document, point)
            .map_err(EditorRuntimeError::Interaction)?;
        let target = target.filter(|id| {
            self.document.active_tool == ToolKind::Pointer
                || self.document.selection.object_ids.contains(id)
        });
        let is_text = target.is_some_and(|id| {
            self.document
                .object(id)
                .is_ok_and(|object| matches!(object.payload, SceneObjectPayload::Text(_)))
        });
        if !is_text {
            return self.route_pointer_press(point, None);
        }

        let Some(object_id) = target else {
            return Ok(ControllerAction::None);
        };
        let placeholder_pristine = self.text_editing.as_ref().is_some_and(|editing| {
            editing.session.object_id() == object_id && editing.placeholder_pristine
        });
        let object = self
            .document
            .object(object_id)
            .map_err(EditorRuntimeError::Interaction)?
            .clone();
        let caret = self.text_hit_position(&object, point, placeholder_pristine)?;

        if let Some(editing) = self.text_editing.as_mut()
            && editing.session.object_id() == object_id
        {
            editing.caret = caret;
            self.pointer_owner = PointerOwner::Canvas;
            return Ok(ControllerAction::Redraw);
        }

        self.finish_text_editing()?;
        self.abort_stroke_creation();
        let _ = self.interaction.abort_pointer(&mut self.document);
        self.document
            .selection
            .select_object(object_id, SelectionMode::Replace);
        let session = self
            .document
            .begin_text_edit_session(object_id)
            .map_err(EditorRuntimeError::Interaction)?;
        self.text_editing = Some(TextEditing {
            session,
            placeholder_pristine: false,
            caret,
        });
        self.pointer_owner = PointerOwner::Canvas;
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn route_pointer_resize_press(
        &mut self,
        point: Point<GlobalLogical>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let can_resize = match self.document.active_tool {
            ToolKind::Pointer => true,
            ToolKind::Region => !self.document.selection.region_ids.is_empty(),
            tool => tool.creates_scene_object() && !self.document.selection.object_ids.is_empty(),
        };
        if !can_resize {
            return Ok(ControllerAction::None);
        }
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        let hover_changed = self.set_toolbar_hover(None);
        self.pointer_owner = PointerOwner::Canvas;
        let result = self
            .interaction
            .pointer_resize_press(&self.document, point)
            .map_err(EditorRuntimeError::Interaction)?;
        Ok(redraw_if_changed(
            action_for_interaction(result),
            text_changed || hover_changed,
        ))
    }

    pub(super) fn pointer_motion(
        &mut self,
        point: Point<GlobalLogical>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        self.update_region_click(point);
        if let Some(creation) = &mut self.stroke_creation {
            point.validate().map_err(EditorRuntimeError::Interaction)?;
            creation.update_point(point, self.modifiers.shift)?;
            return Ok(ControllerAction::Redraw);
        }
        let changed = self
            .interaction
            .pointer_motion(point, self.modifiers)
            .map_err(EditorRuntimeError::Interaction)?;
        if changed {
            self.resolve_pending_text_reflow()?;
        }
        Ok(if changed {
            if matches!(
                self.interaction.preview(),
                Some(
                    InteractionPreview::CreatingRegion(_)
                        | InteractionPreview::TransformingRegions(_)
                        | InteractionPreview::SelectingObjects(_)
                )
            ) {
                ControllerAction::MetadataRedraw
            } else {
                self.active_transform_redraw_bounds()
                    .map_or(ControllerAction::Redraw, ControllerAction::RedrawBounds)
            }
        } else {
            ControllerAction::None
        })
    }

    pub(super) fn route_pointer_motion(
        &mut self,
        point: Point<GlobalLogical>,
        toolbar_item: Option<ToolbarItem>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        match self.pointer_owner {
            PointerOwner::Canvas => self.pointer_motion(point),
            PointerOwner::Toolbar(_) | PointerOwner::None => {
                Ok(if self.set_toolbar_hover(toolbar_item) {
                    ControllerAction::ToolbarRedraw
                } else {
                    ControllerAction::None
                })
            }
        }
    }

    pub(super) fn pointer_release(
        &mut self,
        point: Point<GlobalLogical>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        self.finish_pointer_release(point)
    }

    fn finish_pointer_release(
        &mut self,
        point: Point<GlobalLogical>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        point.validate().map_err(EditorRuntimeError::Interaction)?;
        self.update_region_click(point);
        if let Some((_, id, bounds)) = self.region_extension_click.take() {
            if self
                .document
                .region(id)
                .is_ok_and(|region| region.rect != bounds)
            {
                self.document
                    .transform_region(id, bounds)
                    .map_err(EditorRuntimeError::Interaction)?;
                return Ok(ControllerAction::Redraw);
            }
            return Ok(ControllerAction::None);
        }
        if let Some((_, region)) = self.region_click.take()
            && matches!(
                self.interaction.preview(),
                Some(InteractionPreview::CreatingRegion(_))
            )
        {
            self.interaction.abort_pointer(&mut self.document);
            let id = self
                .document
                .add_region(region)
                .map_err(EditorRuntimeError::Interaction)?;
            self.document
                .selection
                .select_region(id, selection_mode(self.modifiers));
            return Ok(ControllerAction::Redraw);
        }
        if self.stroke_creation.is_some() {
            return self.commit_stroke_creation(Some(point));
        }
        let releasing_object_marquee = matches!(
            self.interaction.preview(),
            Some(InteractionPreview::SelectingObjects(_))
        );
        self.interaction
            .pointer_motion(point, self.modifiers)
            .map_err(EditorRuntimeError::Interaction)?;
        self.resolve_pending_text_reflow()?;
        if matches!(
            self.interaction.preview(),
            Some(InteractionPreview::CreatingObject(object)) if zero_length_arrow(object)
        ) {
            self.interaction.abort_pointer(&mut self.document);
            return Ok(ControllerAction::None);
        }
        let geometry_preview = self.active_geometry_preview().cloned();
        let transform_redraw_bounds = self.active_transform_redraw_bounds();
        let result = self
            .interaction
            .commit_pointer_preview(&mut self.document)
            .map_err(EditorRuntimeError::Interaction)?;
        if result == InteractionResult::GestureCommitted
            && self.document.active_tool == ToolKind::Text
            && let Some(object_id) = self.document.selection.object_ids.last().copied()
        {
            let session = self
                .document
                .begin_new_text_edit_session(object_id)
                .map_err(EditorRuntimeError::Interaction)?;
            self.text_editing = Some(TextEditing {
                session,
                placeholder_pristine: true,
                caret: TextCaretPosition::new(0, TextCaretAffinity::After),
            });
        }
        if result == InteractionResult::GestureCommitted
            && let Some(object) = geometry_preview
        {
            Ok(ControllerAction::GeometryCommitted(object))
        } else if result == InteractionResult::GestureCommitted
            && let Some(bounds) = transform_redraw_bounds
        {
            Ok(ControllerAction::RedrawBounds(bounds))
        } else {
            let action = action_for_interaction(result);
            Ok(
                if releasing_object_marquee && action == ControllerAction::None {
                    // The transient marquee is presentation state, so it must be
                    // removed even when committing it leaves selection unchanged.
                    ControllerAction::MetadataRedraw
                } else {
                    action
                },
            )
        }
    }

    pub(super) fn route_pointer_release(
        &mut self,
        point: Point<GlobalLogical>,
        toolbar_item: Option<ToolbarItem>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let owner = std::mem::take(&mut self.pointer_owner);
        match owner {
            PointerOwner::None => Ok(if self.set_toolbar_hover(toolbar_item) {
                ControllerAction::ToolbarRedraw
            } else {
                ControllerAction::None
            }),
            PointerOwner::Canvas => self.pointer_release(point),
            PointerOwner::Toolbar(pressed) => {
                self.pressed_toolbar = None;
                self.hovered_toolbar = toolbar_item;
                if toolbar_item == Some(pressed) {
                    self.activate_toolbar(pressed)
                        .map(|action| toolbar_redraw_if_changed(action, true))
                } else {
                    Ok(ControllerAction::ToolbarRedraw)
                }
            }
        }
    }

    pub(super) fn pointer_leave(&mut self) -> ControllerAction {
        if self.set_toolbar_hover(None) {
            ControllerAction::ToolbarRedraw
        } else {
            ControllerAction::None
        }
    }

    pub(super) fn key_press(
        &mut self,
        key: EditorKey,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if key == EditorKey::Escape {
            self.abort_pointer();
            return Ok(ControllerAction::Cancel);
        }
        if key == EditorKey::Enter {
            if self.is_editing_text() && self.modifiers.shift {
                return self.insert_text_newline();
            }
            return self.finalize(EditorFinalizeAction::Copy);
        }
        if self.is_editing_text() {
            return match key {
                EditorKey::ArrowLeft => self.move_text_caret(false),
                EditorKey::ArrowRight => self.move_text_caret(true),
                EditorKey::ArrowUp | EditorKey::ArrowDown | EditorKey::Delete => {
                    Ok(ControllerAction::None)
                }
                EditorKey::Escape | EditorKey::Enter => unreachable!("handled above"),
            };
        }
        if key == EditorKey::Delete {
            self.abort_stroke_creation();
        }
        let result = self
            .interaction
            .key_press(&mut self.document, key, self.modifiers)
            .map_err(EditorRuntimeError::Interaction)?;
        match result {
            InteractionResult::CancelCapture => Ok(ControllerAction::Cancel),
            InteractionResult::FinalizeCopy => {
                Ok(ControllerAction::Finalize(EditorFinalizeAction::Copy))
            }
            InteractionResult::EnterDisabledNoRegions => Ok(ControllerAction::Instruction),
            other => Ok(action_for_interaction(other)),
        }
    }

    pub(super) fn finalize(
        &mut self,
        action: EditorFinalizeAction,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        self.finish_text_editing()?;
        if self.stroke_creation.is_some() {
            self.commit_stroke_creation(None)?;
        }
        let result = self
            .interaction
            .key_press(&mut self.document, EditorKey::Enter, self.modifiers)
            .map_err(EditorRuntimeError::Interaction)?;
        match result {
            InteractionResult::FinalizeCopy => Ok(ControllerAction::Finalize(action)),
            InteractionResult::EnterDisabledNoRegions
                if !self.default_capture_regions().is_empty() =>
            {
                Ok(ControllerAction::Finalize(action))
            }
            InteractionResult::EnterDisabledNoRegions => Ok(ControllerAction::Instruction),
            other => Ok(action_for_interaction(other)),
        }
    }

    pub(super) fn undo(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let action = self
            .document
            .undo()
            .map(|changed| {
                if changed {
                    ControllerAction::Redraw
                } else {
                    ControllerAction::None
                }
            })
            .map_err(EditorRuntimeError::Interaction)?;
        self.retain_valid_text_editing();
        Ok(redraw_if_changed(action, text_changed))
    }

    pub(super) fn redo(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let action = self
            .document
            .redo()
            .map(|changed| {
                if changed {
                    ControllerAction::Redraw
                } else {
                    ControllerAction::None
                }
            })
            .map_err(EditorRuntimeError::Interaction)?;
        self.retain_valid_text_editing();
        Ok(redraw_if_changed(action, text_changed))
    }

    pub(super) fn copy_selected(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let selected = self
            .document
            .scene_objects
            .iter()
            .filter(|object| self.document.selection.object_ids.contains(&object.id))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Ok(if text_changed {
                ControllerAction::Redraw
            } else {
                ControllerAction::None
            });
        }
        self.clipboard.objects = selected;
        self.clipboard.paste_count = 0;
        Ok(if text_changed {
            ControllerAction::Redraw
        } else {
            ControllerAction::None
        })
    }

    pub(super) fn cut_selected(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let selected = self
            .document
            .scene_objects
            .iter()
            .filter(|object| self.document.selection.object_ids.contains(&object.id))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Ok(if text_changed {
                ControllerAction::Redraw
            } else {
                ControllerAction::None
            });
        }
        let ids = selected.iter().map(|object| object.id).collect::<Vec<_>>();
        self.clipboard.objects = selected;
        self.clipboard.paste_count = 0;
        self.document
            .delete_objects(&ids)
            .map_err(EditorRuntimeError::Interaction)?;
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn paste(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        if self.clipboard.objects.is_empty() {
            return Ok(if text_changed {
                ControllerAction::Redraw
            } else {
                ControllerAction::None
            });
        }
        let paste_count = self.clipboard.paste_count.saturating_add(1);
        let offset = PASTE_OFFSET * f64::from(paste_count);
        let objects = self.clipboard.objects.clone();
        self.paste_objects(&objects, offset)?;
        self.clipboard.paste_count = paste_count;
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn duplicate_selected(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let objects = self
            .document
            .scene_objects
            .iter()
            .filter(|object| self.document.selection.object_ids.contains(&object.id))
            .cloned()
            .collect::<Vec<_>>();
        if objects.is_empty() {
            return Ok(if text_changed {
                ControllerAction::Redraw
            } else {
                ControllerAction::None
            });
        }
        self.paste_objects(&objects, PASTE_OFFSET)?;
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn select_all_objects(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        if self.document.active_tool != ToolKind::Pointer {
            return Ok(ControllerAction::None);
        }
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let before = self.document.selection.clone();
        self.document.selection.region_ids.clear();
        self.document.selection.object_ids = self
            .document
            .scene_objects
            .iter()
            .map(|object| object.id)
            .collect();
        Ok(if text_changed {
            ControllerAction::Redraw
        } else if self.document.selection != before {
            ControllerAction::MetadataRedraw
        } else {
            ControllerAction::None
        })
    }

    pub(super) fn invert_object_selection(
        &mut self,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if self.document.active_tool != ToolKind::Pointer {
            return Ok(ControllerAction::None);
        }
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        let before = self.document.selection.clone();
        let selected = self.document.selection.object_ids.clone();
        self.document.selection.region_ids.clear();
        self.document.selection.object_ids = self
            .document
            .scene_objects
            .iter()
            .filter(|object| !selected.contains(&object.id))
            .map(|object| object.id)
            .collect();
        Ok(if text_changed || self.document.selection != before {
            ControllerAction::Redraw
        } else {
            ControllerAction::None
        })
    }

    fn paste_objects(
        &mut self,
        objects: &[SceneObject],
        offset: f64,
    ) -> Result<(), EditorRuntimeError> {
        let mut candidate = self.document.clone();
        let objects = objects
            .iter()
            .map(|source| {
                let mut object = source.clone();
                object.id = ObjectId::new();
                object.transform.tx += offset;
                object.transform.ty += offset;
                object
            })
            .collect();
        let pasted = candidate
            .add_objects(objects)
            .map_err(EditorRuntimeError::Interaction)?;
        candidate.selection.region_ids.clear();
        candidate.selection.object_ids = pasted;
        if candidate.active_tool != ToolKind::Pointer {
            candidate.selection.clear();
        }
        self.document = candidate;
        Ok(())
    }

    pub(super) const fn is_editing_text(&self) -> bool {
        self.text_editing.is_some()
    }

    pub(super) fn finish_text_editing(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let Some(editing) = self.text_editing.take() else {
            return Ok(ControllerAction::None);
        };
        let discard = self
            .document
            .object(editing.session.object_id())
            .is_ok_and(|object| {
                editing.placeholder_pristine
                    || matches!(&object.payload, SceneObjectPayload::Text(text) if text.text.is_empty())
            });
        if let Err(error) = self
            .document
            .finish_text_edit_session(&editing.session, discard)
        {
            self.text_editing = Some(editing);
            return Err(EditorRuntimeError::Interaction(error));
        }
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn insert_text(
        &mut self,
        input: &str,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if input.is_empty() || input.chars().any(char::is_control) {
            return Ok(ControllerAction::None);
        }
        self.insert_text_at_caret(input)
    }

    fn insert_text_at_caret(
        &mut self,
        input: &str,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if input.is_empty() {
            return Ok(ControllerAction::None);
        }
        let Some(mut editing) = self.text_editing.take() else {
            return Ok(ControllerAction::None);
        };
        let result = self.insert_text_for_session(&mut editing, input);
        self.text_editing = Some(editing);
        result
    }

    fn insert_text_for_session(
        &mut self,
        editing: &mut TextEditing,
        input: &str,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let object = self
            .document
            .object(editing.session.object_id())
            .map_err(EditorRuntimeError::Interaction)?;
        let SceneObjectPayload::Text(text) = &object.payload else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let mut after = if editing.placeholder_pristine {
            String::new()
        } else {
            text.text.clone()
        };
        if after.len().saturating_add(input.len()) > self.maximum_text_bytes {
            return Ok(ControllerAction::None);
        }
        let caret = if editing.placeholder_pristine {
            0
        } else {
            grapheme_boundary_at_or_before(&after, editing.caret.byte_offset)
        };
        after.insert_str(caret, input);
        let inserted_end = caret + input.len();
        let next_caret = grapheme_boundary_at_or_after(&after, inserted_end);
        self.apply_text_value(&editing.session, after)?;
        editing.placeholder_pristine = false;
        editing.caret = TextCaretPosition::new(next_caret, TextCaretAffinity::Before);
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn insert_text_newline(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        self.insert_text_at_caret("\n")
    }

    pub(super) fn backspace_text(&mut self) -> Result<ControllerAction, EditorRuntimeError> {
        let Some(mut editing) = self.text_editing.take() else {
            return Ok(ControllerAction::None);
        };
        let result = self.backspace_text_for_session(&mut editing);
        self.text_editing = Some(editing);
        result
    }

    fn backspace_text_for_session(
        &mut self,
        editing: &mut TextEditing,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let object = self
            .document
            .object(editing.session.object_id())
            .map_err(EditorRuntimeError::Interaction)?;
        let SceneObjectPayload::Text(text) = &object.payload else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let mut after = if editing.placeholder_pristine {
            String::new()
        } else {
            text.text.clone()
        };
        let caret = if editing.placeholder_pristine {
            0
        } else {
            grapheme_boundary_at_or_before(&after, editing.caret.byte_offset)
        };
        let previous = previous_grapheme_boundary(&after, caret);
        if previous == caret {
            return Ok(ControllerAction::None);
        }
        after.replace_range(previous..caret, "");
        let next_caret = grapheme_boundary_at_or_before(&after, previous);
        self.apply_text_value(&editing.session, after)?;
        editing.placeholder_pristine = false;
        editing.caret = TextCaretPosition::new(next_caret, TextCaretAffinity::After);
        Ok(ControllerAction::Redraw)
    }

    fn apply_text_value(
        &mut self,
        session: &TextEditSession,
        value: String,
    ) -> Result<(), EditorRuntimeError> {
        let object_id = session.object_id();
        let object = self
            .document
            .object(object_id)
            .map_err(EditorRuntimeError::Interaction)?;
        let SceneObjectPayload::Text(mut text) = object.payload.clone() else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let before_bounds = object.local_bounds;
        text.text = value;
        let bounds = self.resolved_text_bounds(&mut text, before_bounds)?;
        self.document
            .update_text_edit_session(session, text, bounds)
            .map_err(EditorRuntimeError::Interaction)
    }

    fn text_hit_position(
        &self,
        object: &SceneObject,
        point: Point<GlobalLogical>,
        placeholder_pristine: bool,
    ) -> Result<TextCaretPosition, EditorRuntimeError> {
        let SceneObjectPayload::Text(mut text) = object.payload.clone() else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        if placeholder_pristine {
            text.text.clear();
        }
        let local = object
            .transform
            .inverse()
            .map_err(EditorRuntimeError::Interaction)?
            .transform_point(point);
        match hit_test_text(&text, object.local_bounds, local, self.maximum_text_bytes)
            .map_err(text_layout_error)?
        {
            Some(geometry) => Ok(geometry.position),
            None => Ok(fallback_text_hit_position(
                &text,
                object.local_bounds,
                local,
            )),
        }
    }

    fn resolved_text_bounds(
        &self,
        text: &mut TextObject,
        before_bounds: Rect<Local>,
    ) -> Result<Rect<Local>, EditorRuntimeError> {
        let Some(measurement) =
            measure_text(text, self.maximum_text_bytes).map_err(text_layout_error)?
        else {
            return fallback_text_bounds(text, before_bounds)
                .map_err(EditorRuntimeError::Interaction);
        };
        text.resolved_faces = measurement.resolved_faces;
        Rect::from_xywh(
            before_bounds.min.x,
            before_bounds.min.y,
            measurement.width,
            measurement.height.max(text.box_height.unwrap_or(0.)),
        )
        .map_err(EditorRuntimeError::Interaction)
    }

    fn resolve_pending_text_reflow(&mut self) -> Result<bool, EditorRuntimeError> {
        let Some(InteractionPreview::ReflowingText(preview)) = self.interaction.preview() else {
            return Ok(false);
        };
        let SceneObjectPayload::Text(mut text) = preview.payload.clone() else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let bounds = self.resolved_text_bounds(&mut text, preview.local_bounds)?;
        self.interaction
            .resolve_text_reflow(bounds.height(), text.resolved_faces)
            .map_err(EditorRuntimeError::Interaction)
    }

    pub(super) fn reorder_selected_objects(
        &mut self,
        direction: ZOrderDirection,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.abort_pointer();
        self.document
            .reorder_selected_objects(direction)
            .map(|changed| {
                if changed || text_changed {
                    ControllerAction::Redraw
                } else {
                    ControllerAction::None
                }
            })
            .map_err(EditorRuntimeError::Interaction)
    }

    fn move_text_caret(&mut self, forward: bool) -> Result<ControllerAction, EditorRuntimeError> {
        let Some(editing) = self.text_editing.as_mut() else {
            return Ok(ControllerAction::None);
        };
        let object = self
            .document
            .object(editing.session.object_id())
            .map_err(EditorRuntimeError::Interaction)?;
        let SceneObjectPayload::Text(text) = &object.payload else {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let value = if editing.placeholder_pristine {
            ""
        } else {
            text.text.as_str()
        };
        let raw_caret = editing.caret.byte_offset.min(value.len());
        let caret = grapheme_boundary_at_or_before(value, raw_caret);
        let next = if raw_caret != caret {
            if forward {
                grapheme_boundary_at_or_after(value, raw_caret)
            } else {
                caret
            }
        } else if forward {
            next_grapheme_boundary(value, caret)
        } else {
            previous_grapheme_boundary(value, caret)
        };
        if next == raw_caret {
            return Ok(ControllerAction::None);
        }
        editing.caret = TextCaretPosition::new(
            next,
            if forward {
                TextCaretAffinity::Before
            } else {
                TextCaretAffinity::After
            },
        );
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn set_modifiers(&mut self, modifiers: InteractionModifiers) {
        self.modifiers = modifiers;
    }

    pub(super) const fn modifiers(&self) -> InteractionModifiers {
        self.modifiers
    }

    pub(super) fn abort_pointer(&mut self) {
        self.region_click = None;
        self.region_extension_click = None;
        self.abort_stroke_creation();
        let _ = self.interaction.abort_pointer(&mut self.document);
        self.pointer_owner = PointerOwner::None;
        self.pressed_toolbar = None;
        if let Some(editing) = self.text_editing.take() {
            let _ = self.document.cancel_text_edit_session(&editing.session);
        }
    }

    pub(super) const fn document(&self) -> &EditorDocument {
        &self.document
    }

    pub(super) fn set_region_targets(
        &mut self,
        targets: Vec<cookie_cutter_editor_protocol::RegionTarget>,
    ) {
        self.region_targets = targets;
    }

    fn update_region_click(&mut self, point: Point<GlobalLogical>) {
        if self
            .region_extension_click
            .is_some_and(|(anchor, _, _)| (point.x - anchor.x).hypot(point.y - anchor.y) > 4.)
        {
            self.region_extension_click = None;
        }
        if self
            .region_click
            .is_some_and(|(anchor, _)| (point.x - anchor.x).hypot(point.y - anchor.y) > 4.0)
        {
            self.region_click = None;
        }
    }

    fn default_capture_regions(&self) -> &[Rect<GlobalLogical>] {
        if self.select_all_screens_by_default {
            &self.implicit_capture_regions
        } else {
            &[]
        }
    }

    pub(super) fn displayed_regions(&self) -> Vec<Rect<GlobalLogical>> {
        let mut regions = self
            .document
            .capture_regions
            .iter()
            .map(|region| region.rect)
            .collect::<Vec<_>>();
        match self.interaction.preview() {
            Some(InteractionPreview::CreatingRegion(preview)) => regions.push(preview),
            Some(InteractionPreview::TransformingRegions(transforms)) => {
                apply_region_previews(&mut regions, &self.document, transforms);
            }
            Some(
                InteractionPreview::CreatingObject(_)
                | InteractionPreview::SelectingObjects(_)
                | InteractionPreview::TransformingObjects(_)
                | InteractionPreview::ReflowingText(_)
                | InteractionPreview::EditingStepStart(_),
            )
            | None => {}
        }
        regions.retain(|region| !region.is_empty());
        if regions.is_empty() {
            self.default_capture_regions().to_vec()
        } else {
            regions
        }
    }

    pub(super) fn borrowed_presentation_objects(&self) -> Option<&[SceneObject]> {
        if self.stroke_creation.is_some() {
            return None;
        }
        match self.interaction.preview() {
            None
            | Some(
                InteractionPreview::CreatingRegion(_)
                | InteractionPreview::TransformingRegions(_)
                | InteractionPreview::SelectingObjects(_),
            ) => Some(&self.document.scene_objects),
            Some(
                InteractionPreview::CreatingObject(_)
                | InteractionPreview::TransformingObjects(_)
                | InteractionPreview::ReflowingText(_)
                | InteractionPreview::EditingStepStart(_),
            ) => None,
        }
    }

    pub(super) fn presentation_metadata(
        &self,
        dim_amount: f64,
        notice: Option<String>,
    ) -> cookie_cutter_editor_protocol::CanvasMetadata {
        let mut regions = self.document.capture_regions.clone();
        self.apply_presentation_region_previews(&mut regions);
        cookie_cutter_editor_protocol::CanvasMetadata {
            dim_amount,
            notice,
            undimmed_regions: self.undimmed_regions_for(&regions),
            regions,
            padded_regions: Vec::new(),
            export_scale_120: 120,
            selected_regions: self.document.selection.region_ids.clone(),
            selected_objects: self.document.selection.object_ids.clone(),
            rotating_objects: self.rotating_objects(),
            editing_object: self.editing_object(),
            object_marquee: self.presentation_chrome().object_marquee,
        }
    }

    pub(super) fn presentation_document(&self) -> EditorDocument {
        let mut document = self.document.render_snapshot();
        document.selection = self.document.selection.clone();
        self.apply_presentation_region_previews(&mut document.capture_regions);
        if let Some(creation) = &self.stroke_creation {
            document.scene_objects.push(creation.object.clone());
        }
        match self.interaction.preview() {
            Some(InteractionPreview::CreatingObject(object)) => {
                document.scene_objects.push(object.clone());
            }
            Some(InteractionPreview::TransformingObjects(transforms)) => {
                for transform in transforms {
                    if let Some(object) = document
                        .scene_objects
                        .iter_mut()
                        .find(|object| object.id == transform.id)
                    {
                        object.transform = transform.after;
                    }
                }
            }
            Some(
                InteractionPreview::ReflowingText(preview)
                | InteractionPreview::EditingStepStart(preview),
            ) => {
                if let Some(object) = document
                    .scene_objects
                    .iter_mut()
                    .find(|object| object.id == preview.id)
                {
                    *object = preview.clone();
                }
            }
            Some(
                InteractionPreview::SelectingObjects(_)
                | InteractionPreview::CreatingRegion(_)
                | InteractionPreview::TransformingRegions(_),
            )
            | None => {}
        }
        document
    }

    pub(super) fn presentation_undimmed_regions(
        &self,
        document: &EditorDocument,
    ) -> Vec<Rect<GlobalLogical>> {
        self.undimmed_regions_for(&document.capture_regions)
    }

    fn apply_presentation_region_previews(&self, regions: &mut Vec<CaptureRegion>) {
        match self.interaction.preview() {
            Some(InteractionPreview::CreatingRegion(preview)) => {
                if !preview.is_empty()
                    && let Ok(region) = CaptureRegion::new(preview)
                {
                    regions.push(region);
                }
            }
            Some(InteractionPreview::TransformingRegions(transforms)) => {
                for transform in transforms {
                    if let Some(region) =
                        regions.iter_mut().find(|region| region.id == transform.id)
                    {
                        region.rect = transform.after;
                    }
                }
            }
            _ => {}
        }
    }

    fn undimmed_regions_for(&self, regions: &[CaptureRegion]) -> Vec<Rect<GlobalLogical>> {
        if regions.is_empty() {
            self.default_capture_regions().to_vec()
        } else {
            regions.iter().map(|region| region.rect).collect()
        }
    }

    pub(super) fn finalization_document(&self) -> Result<EditorDocument, EditorRuntimeError> {
        let mut document = self.document.render_snapshot();
        if document.capture_regions.is_empty() {
            for region in self.default_capture_regions() {
                document
                    .capture_regions
                    .push(CaptureRegion::new(*region).map_err(EditorRuntimeError::Interaction)?);
            }
        }
        Ok(document)
    }

    pub(super) fn drawing_stroke(&self) -> bool {
        self.stroke_creation.is_some()
    }

    pub(super) fn active_stroke_preview(&self) -> Option<ActiveStrokePreview> {
        active_stroke_preview(self.stroke_creation.as_ref()?)
    }

    pub(super) fn active_geometry_preview(&self) -> Option<&SceneObject> {
        let Some(InteractionPreview::CreatingObject(object)) = self.interaction.preview() else {
            return None;
        };
        matches!(
            object.payload,
            SceneObjectPayload::Rectangle(_)
                | SceneObjectPayload::Highlight { .. }
                | SceneObjectPayload::BlurHighlight { .. }
                | SceneObjectPayload::Ellipse(_)
                | SceneObjectPayload::SmartCensor
                | SceneObjectPayload::Arrow(_)
                | SceneObjectPayload::Step(_)
                | SceneObjectPayload::Blur { .. }
                | SceneObjectPayload::Pixelate { .. }
                | SceneObjectPayload::StrongBlur { .. }
                | SceneObjectPayload::StrongPixelate { .. }
        )
        .then_some(object)
        .filter(|object| !zero_length_arrow(object))
    }

    fn active_transform_redraw_bounds(&self) -> Option<Rect<GlobalLogical>> {
        let mut bounds = None;
        match self.interaction.preview()? {
            InteractionPreview::TransformingRegions(transforms) => {
                for transform in transforms {
                    bounds = union_logical_bounds(bounds, Some(transform.before));
                    bounds = union_logical_bounds(bounds, Some(transform.after));
                }
            }
            InteractionPreview::TransformingObjects(transforms) => {
                for transform in transforms {
                    let object = self.document.object(transform.id).ok()?;
                    bounds = union_logical_bounds(
                        bounds,
                        Some(
                            transform
                                .before
                                .transform_rect_bounds(object.visual_local_bounds()),
                        ),
                    );
                    bounds = union_logical_bounds(
                        bounds,
                        Some(
                            transform
                                .after
                                .transform_rect_bounds(object.visual_local_bounds()),
                        ),
                    );
                }
            }
            InteractionPreview::ReflowingText(preview)
            | InteractionPreview::EditingStepStart(preview) => {
                let before = self.document.object(preview.id).ok()?.global_bounds();
                bounds = union_logical_bounds(Some(before), Some(preview.global_bounds()));
            }
            InteractionPreview::CreatingRegion(_)
            | InteractionPreview::CreatingObject(_)
            | InteractionPreview::SelectingObjects(_) => return None,
        }
        bounds
    }

    pub(super) fn active_text_object(&self) -> Option<&SceneObject> {
        let object_id = self.text_editing.as_ref()?.session.object_id();
        self.document.object(object_id).ok()
    }

    pub(super) fn active_text_editor_state(&self) -> Option<(String, usize)> {
        let editing = self.text_editing.as_ref()?;
        let object = self.document.object(editing.session.object_id()).ok()?;
        let SceneObjectPayload::Text(text) = &object.payload else {
            return None;
        };
        Some((
            if editing.placeholder_pristine {
                String::new()
            } else {
                text.text.clone()
            },
            editing.caret.byte_offset,
        ))
    }

    pub(super) fn replace_active_text_from_ui(
        &mut self,
        value: &str,
        cursor_byte: usize,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if value.len() > self.maximum_text_bytes {
            return Ok(ControllerAction::None);
        }
        let Some(mut editing) = self.text_editing.take() else {
            return Ok(ControllerAction::None);
        };
        let object = self
            .document
            .object(editing.session.object_id())
            .map_err(EditorRuntimeError::Interaction)?;
        let SceneObjectPayload::Text(text) = &object.payload else {
            self.text_editing = Some(editing);
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        };
        let current = if editing.placeholder_pristine {
            ""
        } else {
            &text.text
        };
        let changed = current != value;
        if changed {
            self.apply_text_value(&editing.session, value.to_owned())?;
            editing.placeholder_pristine = false;
        }
        let cursor = grapheme_boundary_at_or_before(value, cursor_byte.min(value.len()));
        editing.caret = TextCaretPosition::new(cursor, TextCaretAffinity::Before);
        self.text_editing = Some(editing);
        Ok(if changed {
            ControllerAction::Redraw
        } else {
            ControllerAction::None
        })
    }

    pub(super) fn move_active_text_caret_from_ui(
        &mut self,
        cursor_byte: usize,
    ) -> ControllerAction {
        let Some(editing) = self.text_editing.as_mut() else {
            return ControllerAction::None;
        };
        let Ok(object) = self.document.object(editing.session.object_id()) else {
            return ControllerAction::None;
        };
        let SceneObjectPayload::Text(text) = &object.payload else {
            return ControllerAction::None;
        };
        let value = if editing.placeholder_pristine {
            ""
        } else {
            &text.text
        };
        let cursor = grapheme_boundary_at_or_before(value, cursor_byte.min(value.len()));
        if cursor == editing.caret.byte_offset {
            return ControllerAction::None;
        }
        editing.caret = TextCaretPosition::new(cursor, TextCaretAffinity::Before);
        ControllerAction::MetadataRedraw
    }

    pub(super) fn editing_object(&self) -> Option<ObjectId> {
        self.text_editing
            .as_ref()
            .map(|editing| editing.session.object_id())
    }

    pub(super) const fn active_tool(&self) -> ToolKind {
        self.document.active_tool
    }

    pub(super) fn select_profile(
        &mut self,
        index: u8,
        tools: ToolDefaults,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if index > 9 {
            return Ok(ControllerAction::None);
        }
        self.finish_text_editing()?;
        self.update_tool_defaults(tools)?;
        self.document.set_active_profile(index)?;
        self.document.selection.clear();
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn update_tool_defaults(
        &mut self,
        tool_defaults: ToolDefaults,
    ) -> Result<(), EditorRuntimeError> {
        let validation = Config {
            tools: tool_defaults.clone(),
            ..Config::default()
        };
        validation.validate()?;
        self.tool_defaults = tool_defaults;
        if !self.tool_config.tool_enabled(
            self.document.active_tool,
            self.tool_defaults.rectangle.shape,
        ) {
            self.document.set_active_tool(ToolKind::Region);
        }
        Ok(())
    }

    pub(super) fn update_selected_object_defaults(
        &mut self,
        object_id: ObjectId,
        tool_defaults: ToolDefaults,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        let validation = Config {
            tools: tool_defaults.clone(),
            ..Config::default()
        };
        validation.validate()?;
        if self.document.selection.object_ids.as_slice() != [object_id]
            && self.editing_object() != Some(object_id)
        {
            return Ok(ControllerAction::None);
        }
        let editing_this_text = self
            .text_editing
            .as_ref()
            .is_some_and(|editing| editing.session.object_id() == object_id);
        let text_changed =
            !editing_this_text && self.finish_text_editing()? == ControllerAction::Redraw;
        let object = self
            .document
            .object(object_id)
            .map_err(EditorRuntimeError::Interaction)?
            .clone();
        if matches!(object.payload, SceneObjectPayload::Step(_)) {
            let old_size =
                object.local_bounds.width() * object.transform.xx.hypot(object.transform.yx);
            let ratio = tool_defaults.step.diameter / old_size;
            if (ratio - 1.).abs() > 1e-9 {
                let center = object.transform.transform_point(Point::new(
                    object
                        .local_bounds
                        .min
                        .x
                        .midpoint(object.local_bounds.max.x),
                    object
                        .local_bounds
                        .min
                        .y
                        .midpoint(object.local_bounds.max.y),
                ));
                let mut transform = object.transform;
                transform.xx *= ratio;
                transform.xy *= ratio;
                transform.yx *= ratio;
                transform.yy *= ratio;
                transform.tx = center.x + (transform.tx - center.x) * ratio;
                transform.ty = center.y + (transform.ty - center.y) * ratio;
                self.document
                    .transform_object(object_id, transform)
                    .map_err(EditorRuntimeError::Interaction)?;
            }
        }
        // Property edits become this session's defaults for subsequent marks.
        let next_defaults = tool_defaults.clone();
        let original_payload = object.payload.clone();
        let payload = match object.payload {
            SceneObjectPayload::Pencil(mut pencil) => {
                pencil.width = tool_defaults.pencil.width;
                pencil.color =
                    parse_color(&tool_defaults.pencil.color, tool_defaults.pencil.opacity)?;
                pencil.smoothing = tool_defaults.pencil.smoothing;
                pencil.cap = match tool_defaults.pencil.cap {
                    StrokeCap::Square => CapStyle::Square,
                    StrokeCap::Round => CapStyle::Round,
                };
                SceneObjectPayload::Pencil(pencil)
            }
            SceneObjectPayload::Brush(mut brush) => {
                brush.size = tool_defaults.brush.size;
                brush.hardness = tool_defaults.brush.hardness;
                brush.color = parse_color(&tool_defaults.brush.color, tool_defaults.brush.opacity)?;
                SceneObjectPayload::Brush(brush)
            }
            SceneObjectPayload::Rectangle(mut shape) => {
                apply_shape_defaults(&mut shape, &tool_defaults.rectangle)?;
                SceneObjectPayload::Rectangle(shape)
            }
            SceneObjectPayload::Ellipse(mut shape) => {
                apply_shape_defaults(&mut shape, &tool_defaults.ellipse)?;
                SceneObjectPayload::Ellipse(shape)
            }
            SceneObjectPayload::Arrow(mut arrow) => {
                arrow.stroke_width = tool_defaults.arrow.stroke_width;
                arrow.end_stroke_width = tool_defaults.arrow.end_stroke_width;
                arrow.start_head = tool_defaults.arrow.start_head_style;
                arrow.end_head = tool_defaults.arrow.head_style;
                arrow.stroke_color =
                    parse_color(&tool_defaults.arrow.color, tool_defaults.arrow.opacity)?;
                arrow.head_size = tool_defaults.arrow.head_size;
                arrow.end_head_size = tool_defaults.arrow.end_head_size;
                arrow.end_color = Some(parse_color(
                    tool_defaults
                        .arrow
                        .end_color
                        .as_ref()
                        .unwrap_or(&tool_defaults.arrow.color),
                    tool_defaults
                        .arrow
                        .end_opacity
                        .unwrap_or(tool_defaults.arrow.opacity),
                )?);
                SceneObjectPayload::Arrow(arrow)
            }
            SceneObjectPayload::Step(mut step) => {
                step.fill_color = parse_color(&tool_defaults.step.fill_color, 1.0)?;
                step.text_color = parse_color(&tool_defaults.step.text_color, 1.0)?;
                SceneObjectPayload::Step(step)
            }
            SceneObjectPayload::Text(mut text) => {
                text.font_family = tool_defaults.text.font_family;
                text.font_size = tool_defaults.text.font_size;
                text.alignment = tool_defaults.text.alignment;
                text.vertical_alignment = tool_defaults.text.vertical_alignment;
                text.weight = tool_defaults.text.weight;
                text.color = parse_color(&tool_defaults.text.color, tool_defaults.text.opacity)?;
                text.resolved_faces.clear();
                let bounds = self.resolved_text_bounds(&mut text, object.local_bounds)?;
                if editing_this_text {
                    let editing = self
                        .text_editing
                        .take()
                        .expect("active text identity was checked above");
                    let result = self
                        .document
                        .update_text_edit_session(&editing.session, text, bounds)
                        .map_err(EditorRuntimeError::Interaction);
                    self.text_editing = Some(editing);
                    result?;
                    self.tool_defaults = next_defaults;
                    return Ok(ControllerAction::Redraw);
                }
                self.document
                    .edit_text_layout(object_id, text, bounds)
                    .map_err(EditorRuntimeError::Interaction)?;
                self.tool_defaults = next_defaults;
                return Ok(ControllerAction::Redraw);
            }
            SceneObjectPayload::Highlight { .. } => SceneObjectPayload::Highlight {
                opacity: tool_defaults.highlight.opacity,
                corner_radius: tool_defaults.highlight.corner_radius,
            },
            SceneObjectPayload::BlurHighlight { .. } => SceneObjectPayload::BlurHighlight {
                radius: tool_defaults.blur_highlight.radius,
                corner_radius: tool_defaults.blur_highlight.corner_radius,
            },
            SceneObjectPayload::Blur { .. } => SceneObjectPayload::Blur {
                radius: tool_defaults.blur.radius,
            },
            SceneObjectPayload::SmartCensor
            | SceneObjectPayload::StrongBlur { .. }
            | SceneObjectPayload::StrongPixelate { .. } => {
                return Ok(if text_changed {
                    ControllerAction::Redraw
                } else {
                    ControllerAction::None
                });
            }
            SceneObjectPayload::Pixelate {
                phase_x, phase_y, ..
            } => SceneObjectPayload::Pixelate {
                block_size: tool_defaults.pixelate.block_size,
                phase_x,
                phase_y,
            },
            SceneObjectPayload::Eraser { samples, .. } => SceneObjectPayload::Eraser {
                samples,
                width: tool_defaults.eraser.width,
                hardness: tool_defaults.eraser.hardness,
            },
        };
        if payload != original_payload {
            self.document
                .replace_object_payload(object_id, payload)
                .map_err(EditorRuntimeError::Interaction)?;
        }
        self.tool_defaults = next_defaults;
        Ok(ControllerAction::Redraw)
    }

    pub(super) fn presentation_chrome(&self) -> EditorChrome {
        EditorChrome {
            object_marquee: match self.interaction.preview() {
                Some(InteractionPreview::SelectingObjects(rect)) if !rect.is_empty() => Some(rect),
                _ => None,
            },
        }
    }

    pub(super) const fn toolbar_visual_state(&self) -> ToolbarVisualState {
        ToolbarVisualState {
            hovered: self.hovered_toolbar,
            pressed: self.pressed_toolbar,
            active_tool: self.document.active_tool,
        }
    }

    pub(super) fn into_render_snapshot(self) -> EditorDocument {
        let mut document = self.document.into_render_snapshot();
        if self.select_all_screens_by_default && document.capture_regions.is_empty() {
            document.capture_regions.extend(
                self.implicit_capture_regions
                    .into_iter()
                    .filter_map(|region| CaptureRegion::new(region).ok()),
            );
        }
        document
    }

    fn set_toolbar_hover(&mut self, item: Option<ToolbarItem>) -> bool {
        if self.hovered_toolbar == item {
            return false;
        }
        self.hovered_toolbar = item;
        true
    }

    pub(super) fn activate_toolbar(
        &mut self,
        item: ToolbarItem,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        match item {
            ToolbarItem::Tool(tool) => {
                if !self
                    .tool_config
                    .tool_enabled(tool, self.tool_defaults.rectangle.shape)
                {
                    return Ok(ControllerAction::None);
                }
                let action = self.restore_tool(tool)?;
                let cleared_object_selection = tool != ToolKind::Pointer
                    && (!self.document.selection.object_ids.is_empty()
                        || !self.document.selection.region_ids.is_empty());
                if cleared_object_selection {
                    self.document.selection.clear();
                }
                Ok(if cleared_object_selection {
                    ControllerAction::Redraw
                } else {
                    action
                })
            }
            ToolbarItem::ZOrder(direction) => self.reorder_selected_objects(direction),
            ToolbarItem::Action(action) => self.finalize(action),
        }
    }

    pub(super) fn restore_tool(
        &mut self,
        tool: ToolKind,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if !self
            .tool_config
            .tool_enabled(tool, self.tool_defaults.rectangle.shape)
        {
            return Ok(ControllerAction::None);
        }
        let text_changed = self.finish_text_editing()? == ControllerAction::Redraw;
        self.document.set_active_tool(tool);
        Ok(if text_changed {
            ControllerAction::Redraw
        } else {
            ControllerAction::ToolbarRedraw
        })
    }

    pub(super) fn rotating_objects(&self) -> bool {
        self.interaction.phase() == cookie_cutter_core::InteractionPhase::RotatingObjects
    }

    fn retain_valid_text_editing(&mut self) {
        if self.text_editing.as_ref().is_some_and(|editing| {
            !self
                .document
                .scene_objects
                .iter()
                .any(|object| object.id == editing.session.object_id())
        }) {
            self.text_editing = None;
            return;
        }
        if let Some(editing) = self.text_editing.as_mut()
            && let Ok(object) = self.document.object(editing.session.object_id())
            && let SceneObjectPayload::Text(text) = &object.payload
        {
            editing.caret.byte_offset =
                grapheme_boundary_at_or_before(&text.text, editing.caret.byte_offset);
        }
    }

    fn commit_stroke_creation(
        &mut self,
        point: Option<Point<GlobalLogical>>,
    ) -> Result<ControllerAction, EditorRuntimeError> {
        if let Some(point) = point
            && let Err(error) = point.validate()
        {
            self.abort_stroke_creation();
            return Err(EditorRuntimeError::Interaction(error));
        }
        let Some(mut creation) = self.stroke_creation.take() else {
            return Ok(ControllerAction::None);
        };
        if let Some(point) = point
            && let Err(error) = creation.update_point(point, self.modifiers.shift)
        {
            self.document.selection = creation.selection_before;
            return Err(error);
        }
        if let Err(error) = creation.object.validate(usize::MAX) {
            self.document.selection = creation.selection_before;
            return Err(EditorRuntimeError::Interaction(error));
        }
        let preview = active_stroke_preview(&creation);
        let id = creation.object.id;
        if let Err(error) = self.document.add_object(creation.object) {
            self.document.selection = creation.selection_before;
            return Err(EditorRuntimeError::Interaction(error));
        }
        self.document
            .selection
            .select_object(id, creation.selection_mode);
        Ok(preview.map_or(ControllerAction::Redraw, ControllerAction::StrokeCommitted))
    }

    fn abort_stroke_creation(&mut self) {
        if let Some(creation) = self.stroke_creation.take() {
            self.document.selection = creation.selection_before;
        }
    }
}

fn zero_length_arrow(object: &SceneObject) -> bool {
    let SceneObjectPayload::Arrow(arrow) = &object.payload else {
        return false;
    };
    (arrow.end.x - arrow.start.x).hypot(arrow.end.y - arrow.start.y) <= f64::EPSILON
}

fn active_stroke_preview(creation: &StrokeCreation) -> Option<ActiveStrokePreview> {
    let samples = stroke_samples(&creation.object.payload).ok()?;
    let to = samples.last()?.position;
    let from = samples
        .get(samples.len().saturating_sub(2))
        .map_or(to, |sample| sample.position);
    let (width, hardness, color) = match &creation.object.payload {
        SceneObjectPayload::Pencil(pencil) => (pencil.width, 1.0, pencil.color),
        SceneObjectPayload::Brush(brush) => (brush.size, brush.hardness, brush.color),
        _ => return None,
    };
    Some(ActiveStrokePreview {
        from: creation.object.transform.transform_point(from),
        to: creation.object.transform.transform_point(to),
        width,
        hardness,
        color,
    })
}

const fn is_freehand_tool(tool: ToolKind) -> bool {
    matches!(tool, ToolKind::Pencil | ToolKind::Brush | ToolKind::Eraser)
}

const fn selection_mode(modifiers: InteractionModifiers) -> SelectionMode {
    if modifiers.control {
        SelectionMode::Toggle
    } else if modifiers.shift {
        SelectionMode::Add
    } else {
        SelectionMode::Replace
    }
}

fn text_layout_error(_: cookie_cutter_render::RenderError) -> EditorRuntimeError {
    EditorRuntimeError::Interaction(cookie_cutter_core::CoreError::InvalidCommand(
        "text shaping was interrupted",
    ))
}

#[derive(Clone, Copy)]
struct FallbackCaret {
    position: TextCaretPosition,
    x: f64,
    y: f64,
}

fn visit_fallback_carets(
    text: &TextObject,
    bounds: Rect<Local>,
    mut visit: impl FnMut(FallbackCaret),
) {
    let advance = text.font_size * 1.1;
    let line_height = text.font_size * 1.4;
    let wrap_width = text.wrap_width.map(|width| width.min(bounds.width()));
    let mut x = 0.0_f64;
    let mut line = 0_u32;
    let mut emit = |byte_offset, affinity, x: f64, line: u32| {
        let caret_width = (text.font_size / 16.0).max(1.0).min(bounds.width());
        let caret_height = line_height.max(1.0).min(bounds.height());
        let x = (bounds.min.x + x).clamp(bounds.min.x, bounds.max.x - caret_width);
        let y = (bounds.min.y + f64::from(line) * line_height)
            .clamp(bounds.min.y, bounds.max.y - caret_height);
        visit(FallbackCaret {
            position: TextCaretPosition::new(byte_offset, affinity),
            x,
            y,
        });
    };

    emit(0, TextCaretAffinity::After, x, line);
    for (offset, grapheme) in text.text.grapheme_indices(true) {
        let end = offset + grapheme.len();
        if grapheme == "\n" {
            emit(offset, TextCaretAffinity::After, x, line);
            line = line.saturating_add(1);
            x = 0.0;
            emit(end, TextCaretAffinity::After, x, line);
            continue;
        }
        let characters = u32::try_from(grapheme.chars().count()).unwrap_or(u32::MAX);
        let grapheme_width = f64::from(characters) * advance;
        if wrap_width.is_some_and(|width| x > 0.0 && x + grapheme_width > width) {
            line = line.saturating_add(1);
            x = 0.0;
        }
        emit(offset, TextCaretAffinity::After, x, line);
        x += grapheme_width;
        emit(end, TextCaretAffinity::Before, x, line);
    }
}

fn fallback_text_hit_position(
    text: &TextObject,
    bounds: Rect<Local>,
    point: Point<Local>,
) -> TextCaretPosition {
    let line_height = (text.font_size * 1.4).max(1.0);
    let mut best = None;
    visit_fallback_carets(text, bounds, |candidate| {
        let line_bottom = (candidate.y + line_height).min(bounds.max.y);
        let vertical_distance = if point.y < candidate.y {
            candidate.y - point.y
        } else if point.y > line_bottom {
            point.y - line_bottom
        } else {
            0.0
        };
        let horizontal_distance = (candidate.x - point.x).abs();
        if best.is_none_or(
            |(best_vertical, best_horizontal, _): (f64, f64, FallbackCaret)| {
                vertical_distance
                    .total_cmp(&best_vertical)
                    .then(horizontal_distance.total_cmp(&best_horizontal))
                    .is_lt()
            },
        ) {
            best = Some((vertical_distance, horizontal_distance, candidate));
        }
    });
    best.map_or_else(TextCaretPosition::default, |(_, _, caret)| caret.position)
}

fn grapheme_boundary_at_or_before(value: &str, byte_index: usize) -> usize {
    let target = byte_index.min(value.len());
    if target == value.len() {
        return value.len();
    }
    value
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|index| *index <= target)
        .last()
        .unwrap_or(0)
}

fn grapheme_boundary_at_or_after(value: &str, byte_index: usize) -> usize {
    let target = byte_index.min(value.len());
    value
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .find(|index| *index >= target)
        .unwrap_or(value.len())
}

fn previous_grapheme_boundary(value: &str, byte_index: usize) -> usize {
    let current = grapheme_boundary_at_or_before(value, byte_index);
    value
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .take_while(|index| *index < current)
        .last()
        .unwrap_or(0)
}

fn next_grapheme_boundary(value: &str, byte_index: usize) -> usize {
    let current = grapheme_boundary_at_or_before(value, byte_index);
    value
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .find(|index| *index > current)
        .unwrap_or(value.len())
}

impl StrokeCreation {
    fn new(
        mut object: SceneObject,
        anchor: Point<GlobalLogical>,
        selection_before: Selection,
        selection_mode: SelectionMode,
    ) -> Result<Self, EditorRuntimeError> {
        anchor.validate().map_err(EditorRuntimeError::Interaction)?;
        object.transform =
            Affine::<Local, GlobalLogical>::new(1.0, 0.0, 0.0, 1.0, anchor.x, anchor.y);
        object.local_bounds = stroke_bounds(0.0, 0.0, 0.0, 0.0)?;
        let samples = stroke_samples_mut(&mut object.payload)?;
        samples.clear();
        samples.push(unit_stroke_sample(Point::new(0.0, 0.0)));
        object
            .validate(usize::MAX)
            .map_err(EditorRuntimeError::Interaction)?;
        Ok(Self {
            object,
            anchor,
            last_point: anchor,
            min_x: 0.0,
            min_y: 0.0,
            max_x: 0.0,
            max_y: 0.0,
            selection_before,
            selection_mode,
        })
    }

    fn append_point(&mut self, point: Point<GlobalLogical>) -> Result<bool, EditorRuntimeError> {
        if point == self.last_point {
            return Ok(false);
        }
        let local = Point::<Local>::new(point.x - self.anchor.x, point.y - self.anchor.y);
        local.validate().map_err(EditorRuntimeError::Interaction)?;

        let candidate_min_x = self.min_x.min(local.x);
        let candidate_min_y = self.min_y.min(local.y);
        let candidate_max_x = self.max_x.max(local.x);
        let candidate_max_y = self.max_y.max(local.y);
        let candidate_bounds = stroke_bounds(
            candidate_min_x,
            candidate_min_y,
            candidate_max_x,
            candidate_max_y,
        )?;
        let sample = unit_stroke_sample(local);
        let decimated = {
            let samples = stroke_samples_mut(&mut self.object.payload)?;
            if tail_sample_is_redundant(samples, sample.position) {
                *samples
                    .last_mut()
                    .expect("an active freehand stroke always has a sample") = sample;
                false
            } else {
                let decimated = samples.len() >= MAX_FREEHAND_SAMPLES;
                if decimated {
                    decimate_stroke_samples(samples);
                }
                debug_assert!(samples.len() < MAX_FREEHAND_SAMPLES);
                samples.push(sample);
                decimated
            }
        };

        if decimated {
            let (min_x, min_y, max_x, max_y) =
                sample_extrema(stroke_samples(&self.object.payload)?)
                    .expect("an active freehand stroke always has a sample");
            self.min_x = min_x;
            self.min_y = min_y;
            self.max_x = max_x;
            self.max_y = max_y;
            self.object.local_bounds = stroke_bounds(min_x, min_y, max_x, max_y)?;
        } else {
            self.min_x = candidate_min_x;
            self.min_y = candidate_min_y;
            self.max_x = candidate_max_x;
            self.max_y = candidate_max_y;
            self.object.local_bounds = candidate_bounds;
        }
        self.last_point = point;

        let sample_count = stroke_samples(&self.object.payload)?.len();
        debug_assert!(sample_count <= MAX_FREEHAND_SAMPLES);
        debug_assert!(
            sample_count.saturating_mul(size_of::<StrokeSample>()) <= MAX_FREEHAND_SAMPLE_BYTES
        );
        Ok(true)
    }

    fn update_point(
        &mut self,
        point: Point<GlobalLogical>,
        constrain_to_45_degrees: bool,
    ) -> Result<bool, EditorRuntimeError> {
        if constrain_to_45_degrees && stroke_supports_straight_line(&self.object.payload) {
            let endpoint = snap_line_endpoint_45(self.anchor, point)
                .map_err(EditorRuntimeError::Interaction)?;
            return self.replace_with_straight_line(endpoint);
        }
        self.append_point(point)
    }

    fn replace_with_straight_line(
        &mut self,
        endpoint: Point<GlobalLogical>,
    ) -> Result<bool, EditorRuntimeError> {
        let changed = endpoint != self.last_point
            || stroke_samples(&self.object.payload).is_ok_and(|samples| samples.len() != 2);
        let local = Point::<Local>::new(endpoint.x - self.anchor.x, endpoint.y - self.anchor.y);
        local.validate().map_err(EditorRuntimeError::Interaction)?;
        let samples = stroke_samples_mut(&mut self.object.payload)?;
        samples.clear();
        samples.push(unit_stroke_sample(Point::new(0.0, 0.0)));
        if local != Point::new(0.0, 0.0) {
            samples.push(unit_stroke_sample(local));
        }
        self.min_x = local.x.min(0.0);
        self.min_y = local.y.min(0.0);
        self.max_x = local.x.max(0.0);
        self.max_y = local.y.max(0.0);
        self.object.local_bounds = stroke_bounds(self.min_x, self.min_y, self.max_x, self.max_y)?;
        self.last_point = endpoint;
        Ok(changed)
    }
}

const fn unit_stroke_sample(position: Point<Local>) -> StrokeSample {
    StrokeSample {
        position,
        pressure: 1.0,
        opacity: 1.0,
    }
}

fn stroke_samples(payload: &SceneObjectPayload) -> Result<&[StrokeSample], EditorRuntimeError> {
    match payload {
        SceneObjectPayload::Pencil(pencil) => Ok(&pencil.samples),
        SceneObjectPayload::Brush(brush) => Ok(&brush.samples),
        SceneObjectPayload::Eraser { samples, .. } => Ok(samples),
        _ => Err(EditorRuntimeError::Interaction(
            cookie_cutter_core::CoreError::WrongObjectKind,
        )),
    }
}

fn stroke_samples_mut(
    payload: &mut SceneObjectPayload,
) -> Result<&mut Vec<StrokeSample>, EditorRuntimeError> {
    match payload {
        SceneObjectPayload::Pencil(pencil) => Ok(&mut pencil.samples),
        SceneObjectPayload::Brush(brush) => Ok(&mut brush.samples),
        SceneObjectPayload::Eraser { samples, .. } => Ok(samples),
        _ => Err(EditorRuntimeError::Interaction(
            cookie_cutter_core::CoreError::WrongObjectKind,
        )),
    }
}

const fn stroke_supports_straight_line(payload: &SceneObjectPayload) -> bool {
    matches!(
        payload,
        SceneObjectPayload::Pencil(_) | SceneObjectPayload::Brush(_)
    )
}

fn stroke_bounds(
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> Result<Rect<Local>, EditorRuntimeError> {
    Rect::from_xywh(
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    )
    .map_err(EditorRuntimeError::Interaction)
}

fn sample_extrema(samples: &[StrokeSample]) -> Option<(f64, f64, f64, f64)> {
    let first = samples.first()?.position;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x;
    let mut max_y = first.y;
    for point in samples.iter().skip(1).map(|sample| sample.position) {
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    Some((min_x, min_y, max_x, max_y))
}

fn tail_sample_is_redundant(samples: &[StrokeSample], next: Point<Local>) -> bool {
    let [.., previous, current] = samples else {
        return false;
    };
    let segment_x = next.x - previous.position.x;
    let segment_y = next.y - previous.position.y;
    let segment_squared = segment_x.mul_add(segment_x, segment_y * segment_y);
    if !segment_squared.is_finite() || segment_squared <= f64::EPSILON {
        return false;
    }
    let current_x = current.position.x - previous.position.x;
    let current_y = current.position.y - previous.position.y;
    let projection = current_x.mul_add(segment_x, current_y * segment_y) / segment_squared;
    if !projection.is_finite() || !(0.0..=1.0).contains(&projection) {
        return false;
    }
    let projected_x = previous.position.x + projection * segment_x;
    let projected_y = previous.position.y + projection * segment_y;
    let distance_x = current.position.x - projected_x;
    let distance_y = current.position.y - projected_y;
    let distance_squared = distance_x.mul_add(distance_x, distance_y * distance_y);
    distance_squared.is_finite() && distance_squared <= FREEHAND_COALESCE_DISTANCE_SQUARED
}

fn decimate_stroke_samples(samples: &mut Vec<StrokeSample>) {
    debug_assert!(samples.len() >= 4);
    let final_index = samples.len() - 1;
    let mut read = 1;
    let mut write = 1;
    while read < final_index {
        if read + 1 == final_index {
            samples[write] = samples[read];
            write += 1;
            break;
        }
        let segment_start = samples[write - 1].position;
        let segment_end = samples[(read + 2).min(final_index)].position;
        let first = samples[read];
        let second = samples[read + 1];
        samples[write] = if sample_importance(first.position, segment_start, segment_end)
            >= sample_importance(second.position, segment_start, segment_end)
        {
            first
        } else {
            second
        };
        write += 1;
        read += 2;
    }
    samples[write] = samples[final_index];
    samples.truncate(write + 1);
}

fn sample_importance(point: Point<Local>, start: Point<Local>, end: Point<Local>) -> f64 {
    let segment_x = end.x - start.x;
    let segment_y = end.y - start.y;
    let segment_squared = segment_x.mul_add(segment_x, segment_y * segment_y);
    if !segment_squared.is_finite() || segment_squared <= f64::EPSILON {
        return f64::INFINITY;
    }
    let projection = ((point.x - start.x).mul_add(segment_x, (point.y - start.y) * segment_y)
        / segment_squared)
        .clamp(0.0, 1.0);
    let distance_x = point.x - (start.x + projection * segment_x);
    let distance_y = point.y - (start.y + projection * segment_y);
    let distance_squared = distance_x.mul_add(distance_x, distance_y * distance_y);
    if distance_squared.is_finite() {
        distance_squared
    } else {
        f64::INFINITY
    }
}

fn build_tool_prototype(
    tool: ToolKind,
    defaults: &ToolDefaults,
    document: &EditorDocument,
    anchor: Point<GlobalLogical>,
) -> Result<SceneObject, EditorRuntimeError> {
    let (width, height, payload) = match tool {
        ToolKind::Pencil => {
            let config = &defaults.pencil;
            (
                DEFAULT_DRAG_SIZE,
                DEFAULT_DRAG_SIZE,
                SceneObjectPayload::Pencil(PencilObject {
                    samples: diagonal_samples(DEFAULT_DRAG_SIZE),
                    width: config.width,
                    color: parse_color(&config.color, config.opacity)?,
                    smoothing: config.smoothing,
                    cap: match config.cap {
                        StrokeCap::Square => CapStyle::Square,
                        StrokeCap::Round => CapStyle::Round,
                    },
                }),
            )
        }
        ToolKind::Brush => {
            let config = &defaults.brush;
            (
                DEFAULT_DRAG_SIZE,
                DEFAULT_DRAG_SIZE,
                SceneObjectPayload::Brush(BrushObject {
                    samples: diagonal_samples(DEFAULT_DRAG_SIZE),
                    size: config.size,
                    hardness: config.hardness,
                    color: parse_color(&config.color, config.opacity)?,
                }),
            )
        }
        ToolKind::Rectangle | ToolKind::Ellipse => {
            let config = if tool == ToolKind::Rectangle {
                &defaults.rectangle
            } else {
                &defaults.ellipse
            };
            let style = ShapeStyle {
                shape: config.shape,
                sides: config.sides,
                stroke_color: parse_color(&config.stroke_color, config.stroke_opacity)?,
                stroke_width: config.stroke_width,
                fill_color: parse_color(&config.fill_color, config.fill_opacity)?,
                corner_radius: config.corner_radius,
            };
            (
                DEFAULT_DRAG_SIZE,
                DEFAULT_DRAG_SIZE,
                if tool == ToolKind::Rectangle {
                    SceneObjectPayload::Rectangle(style)
                } else {
                    SceneObjectPayload::Ellipse(style)
                },
            )
        }
        ToolKind::Arrow => {
            let config = &defaults.arrow;
            (
                DEFAULT_DRAG_SIZE,
                DEFAULT_DRAG_SIZE,
                SceneObjectPayload::Arrow(ArrowObject {
                    end_color: Some(parse_color(
                        config.end_color.as_ref().unwrap_or(&config.color),
                        config.end_opacity.unwrap_or(config.opacity),
                    )?),
                    end_head_size: config.end_head_size,
                    end_stroke_width: config.end_stroke_width,
                    start_head: config.start_head_style,
                    end_head: config.head_style,
                    start: Point::new(0.0, 0.0),
                    end: Point::new(DEFAULT_DRAG_SIZE, DEFAULT_DRAG_SIZE),
                    stroke_color: parse_color(&config.color, config.opacity)?,
                    stroke_width: config.stroke_width,
                    head_size: config.head_size,
                }),
            )
        }
        ToolKind::Step => {
            let config = &defaults.step;
            (
                config.diameter,
                config.diameter,
                SceneObjectPayload::Step(StepObject {
                    profile: 0,
                    start: None,
                    label: document.next_step_number(),
                    fill_color: parse_color(&config.fill_color, 1.0)?,
                    text_color: parse_color(&config.text_color, 1.0)?,
                }),
            )
        }
        ToolKind::Text => {
            let config = &defaults.text;
            let height = config.font_size * 1.5;
            (
                config.font_size * 8.0,
                height,
                SceneObjectPayload::Text(TextObject {
                    vertical_alignment: config.vertical_alignment,
                    box_height: None,
                    text: TEXT_PLACEHOLDER.to_owned(),
                    font_family: config.font_family.clone(),
                    resolved_faces: Vec::new(),
                    font_size: config.font_size,
                    wrap_width: None,
                    alignment: config.alignment,
                    weight: config.weight,
                    color: parse_color(&config.color, config.opacity)?,
                }),
            )
        }
        ToolKind::Highlight => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::Highlight {
                opacity: defaults.highlight.opacity,
                corner_radius: defaults.highlight.corner_radius,
            },
        ),
        ToolKind::BlurHighlight => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::BlurHighlight {
                radius: defaults.blur_highlight.radius,
                corner_radius: defaults.blur_highlight.corner_radius,
            },
        ),
        ToolKind::Blur => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::Blur {
                radius: defaults.blur.radius,
            },
        ),
        ToolKind::SmartCensor => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::SmartCensor,
        ),
        ToolKind::Pixelate => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::Pixelate {
                block_size: defaults.pixelate.block_size,
                phase_x: 0.0,
                phase_y: 0.0,
            },
        ),
        ToolKind::StrongBlur => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::StrongBlur {
                radius: defaults
                    .strong_blur
                    .radius
                    .max(defaults.blur.radius * 4.0)
                    .min(1_024.0),
                seed: strong_effect_seed(document, anchor, tool),
            },
        ),
        ToolKind::StrongPixelate => (
            DEFAULT_DRAG_SIZE,
            DEFAULT_DRAG_SIZE,
            SceneObjectPayload::StrongPixelate {
                block_size: defaults
                    .strong_pixelate
                    .block_size
                    .max(defaults.pixelate.block_size * 4.0)
                    .min(1_024.0),
                seed: strong_effect_seed(document, anchor, tool),
            },
        ),
        ToolKind::Eraser => {
            let config = &defaults.eraser;
            (
                DEFAULT_DRAG_SIZE,
                DEFAULT_DRAG_SIZE,
                SceneObjectPayload::Eraser {
                    samples: diagonal_samples(DEFAULT_DRAG_SIZE),
                    width: config.width,
                    hardness: config.hardness,
                },
            )
        }
        ToolKind::Region | ToolKind::Pointer => {
            return Err(EditorRuntimeError::Interaction(
                cookie_cutter_core::CoreError::WrongObjectKind,
            ));
        }
    };
    let bounds = Rect::<Local>::from_xywh(0.0, 0.0, width, height)
        .map_err(EditorRuntimeError::Interaction)?;
    SceneObject::new(
        Affine::<Local, GlobalLogical>::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        bounds,
        payload,
    )
    .map_err(EditorRuntimeError::Interaction)
}

fn diagonal_samples(size: f64) -> Vec<StrokeSample> {
    vec![
        StrokeSample {
            position: Point::new(0.0, 0.0),
            pressure: 1.0,
            opacity: 1.0,
        },
        StrokeSample {
            position: Point::new(size, size),
            pressure: 1.0,
            opacity: 1.0,
        },
    ]
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "validated normalized configuration opacity is intentionally stored as f32 scene color"
)]
fn parse_color(color: &HexColor, opacity: f64) -> Result<Rgba, EditorRuntimeError> {
    let digits = color.0.strip_prefix('#').ok_or({
        EditorRuntimeError::Interaction(cookie_cutter_core::CoreError::InvalidGeometry(
            "tool color must start with #",
        ))
    })?;
    let channel = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&digits[range], 16).map_err(|_| {
            EditorRuntimeError::Interaction(cookie_cutter_core::CoreError::InvalidGeometry(
                "tool color contains invalid hexadecimal digits",
            ))
        })
    };
    let red = channel(0..2)?;
    let green = channel(2..4)?;
    let blue = channel(4..6)?;
    let encoded_alpha = if digits.len() == 8 {
        channel(6..8)?
    } else {
        255
    };
    Rgba {
        red: f32::from(red) / 255.0,
        green: f32::from(green) / 255.0,
        blue: f32::from(blue) / 255.0,
        alpha: (f64::from(encoded_alpha) / 255.0 * opacity).clamp(0.0, 1.0) as f32,
    }
    .validate()
    .map_err(EditorRuntimeError::Interaction)
}

fn apply_shape_defaults(
    shape: &mut ShapeStyle,
    defaults: &cookie_cutter_core::config::ShapeToolConfig,
) -> Result<(), EditorRuntimeError> {
    shape.shape = defaults.shape;
    shape.sides = defaults.sides;
    shape.stroke_color = parse_color(&defaults.stroke_color, defaults.stroke_opacity)?;
    shape.stroke_width = defaults.stroke_width;
    shape.fill_color = parse_color(&defaults.fill_color, defaults.fill_opacity)?;
    shape.corner_radius = defaults.corner_radius;
    Ok(())
}

fn strong_effect_seed(
    document: &EditorDocument,
    anchor: Point<GlobalLogical>,
    tool: ToolKind,
) -> u64 {
    let session = document.session_id.as_bytes();
    let low = u64::from_le_bytes(session[..8].try_into().expect("UUID has sixteen bytes"));
    let high = u64::from_le_bytes(session[8..].try_into().expect("UUID has sixteen bytes"));
    let kind = match tool {
        ToolKind::StrongBlur => 0x73_62_6c_72_u64,
        ToolKind::StrongPixelate => 0x73_70_69_78_u64,
        _ => 0,
    };
    low ^ high.rotate_left(17)
        ^ anchor.x.to_bits().rotate_left(29)
        ^ anchor.y.to_bits().rotate_left(43)
        ^ u64::try_from(document.scene_objects.len())
            .unwrap_or(u64::MAX)
            .rotate_left(7)
        ^ kind
}

fn action_for_interaction(result: InteractionResult) -> ControllerAction {
    match result {
        InteractionResult::NoChange | InteractionResult::ObjectCreationRequested(_) => {
            ControllerAction::None
        }
        InteractionResult::SelectionChanged => ControllerAction::MetadataRedraw,
        InteractionResult::GestureStarted(_)
        | InteractionResult::GestureCommitted
        | InteractionResult::GestureDiscarded
        | InteractionResult::DocumentChanged => ControllerAction::Redraw,
        InteractionResult::CancelCapture => ControllerAction::Cancel,
        InteractionResult::FinalizeCopy => ControllerAction::Finalize(EditorFinalizeAction::Copy),
        InteractionResult::EnterDisabledNoRegions => ControllerAction::Instruction,
    }
}

fn union_logical_bounds(
    left: Option<Rect<GlobalLogical>>,
    right: Option<Rect<GlobalLogical>>,
) -> Option<Rect<GlobalLogical>> {
    match (left, right) {
        (Some(left), Some(right)) => Rect::from_min_max(
            Point::new(left.min.x.min(right.min.x), left.min.y.min(right.min.y)),
            Point::new(left.max.x.max(right.max.x), left.max.y.max(right.max.y)),
        )
        .ok(),
        (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
        (None, None) => None,
    }
}

fn redraw_if_changed(action: ControllerAction, changed: bool) -> ControllerAction {
    if changed && matches!(action, ControllerAction::None) {
        ControllerAction::Redraw
    } else {
        action
    }
}

fn toolbar_redraw_if_changed(action: ControllerAction, changed: bool) -> ControllerAction {
    if changed && matches!(action, ControllerAction::None) {
        ControllerAction::ToolbarRedraw
    } else {
        action
    }
}

fn apply_region_previews(
    regions: &mut [Rect<GlobalLogical>],
    document: &EditorDocument,
    transforms: &[RegionTransform],
) {
    for transform in transforms {
        if let Some(index) = document
            .capture_regions
            .iter()
            .position(|region| region.id == transform.id)
        {
            regions[index] = transform.after;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use cookie_cutter_core::{
        EditorKey, GlobalLogical, InteractionModifiers, InteractionPreview, Point, SceneObject,
        SceneObjectKind, SelectionMode, TextAlignment, TextWeight, ToolKind, ZOrderDirection,
        config::{Config, HexColor},
        scene::{SceneObjectPayload, StrokeSample},
    };
    use cookie_cutter_render::{hit_test_text, text_caret_geometry};
    use unicode_segmentation::UnicodeSegmentation;

    use cookie_cutter_core::Rect as CoreRect;

    use super::{
        ControllerAction, EditorController, EditorFinalizeAction, MAX_FREEHAND_SAMPLE_BYTES,
        MAX_FREEHAND_SAMPLES, TextCaretAffinity, TextCaretPosition, ToolbarItem,
        build_tool_prototype,
    };

    fn controller_with_region() -> EditorController {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller
            .document
            .add_region(cookie_cutter_core::Rect::from_xywh(0.0, 0.0, 100.0, 100.0).unwrap())
            .unwrap();
        controller
    }

    #[test]
    fn undimmed_regions_use_the_supplied_presentation_snapshot() {
        let implicit = CoreRect::from_xywh(-640., 0., 640., 480.).unwrap();
        let controller =
            EditorController::new_with_capture_regions(&Config::default(), vec![implicit]).unwrap();
        let mut preview = controller.presentation_document();
        assert_eq!(
            controller.presentation_undimmed_regions(&preview),
            vec![implicit]
        );
        let drawn = CoreRect::from_xywh(-150., 20., 80., 60.).unwrap();
        preview
            .capture_regions
            .push(cookie_cutter_core::CaptureRegion::new(drawn).unwrap());
        assert_eq!(
            controller.presentation_undimmed_regions(&preview),
            vec![drawn]
        );
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn highlights_are_rectangular_single_undoable_gestures() {
        for tool in [ToolKind::Highlight, ToolKind::BlurHighlight] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            controller
                .route_pointer_press(Point::new(20., 20.), None)
                .unwrap();
            controller
                .route_pointer_release(Point::new(80., 50.), None)
                .unwrap();
            let object = &controller.document.scene_objects[0];
            assert_eq!(
                object.global_bounds(),
                CoreRect::from_xywh(20., 20., 60., 30.).unwrap()
            );
            match &object.payload {
                SceneObjectPayload::Highlight {
                    opacity,
                    corner_radius,
                } => {
                    assert_eq!((*opacity, *corner_radius), (0.6, 16.));
                }
                SceneObjectPayload::BlurHighlight {
                    radius,
                    corner_radius,
                } => {
                    assert_eq!((*radius, *corner_radius), (12., 16.));
                }
                _ => panic!("unexpected tool payload"),
            }
            let object = object.clone();
            controller.document.undo().unwrap();
            assert!(controller.document.scene_objects.is_empty());
            controller.document.redo().unwrap();
            assert_eq!(controller.document.scene_objects, [object]);
        }
    }

    #[test]
    fn disabled_tools_cannot_be_activated_restored_or_selected_as_defaults() {
        let config = Config::from_toml(
            "[editor]\ndefault_tool = 'pencil'\ndisabled_tools = ['pencil','star']",
        )
        .unwrap();
        let mut controller = EditorController::new(&config).unwrap();
        assert_eq!(controller.document.active_tool, ToolKind::Region);
        assert_eq!(
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Pencil))
                .unwrap(),
            ControllerAction::None
        );
        assert_eq!(
            controller.restore_tool(ToolKind::Pencil).unwrap(),
            ControllerAction::None
        );
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Rectangle))
            .unwrap();
        let mut tools = config.tools.clone();
        tools.rectangle.shape = cookie_cutter_core::config::ShapeKind::Star;
        controller.select_profile(1, tools).unwrap();
        assert_eq!(controller.document.active_tool, ToolKind::Region);
    }

    #[test]
    fn imported_document_uses_whole_image_only_until_an_explicit_region_exists() {
        let implicit = CoreRect::from_xywh(0.0, 0.0, 640.0, 480.0).unwrap();
        let mut controller =
            EditorController::new_with_capture_regions(&Config::default(), vec![implicit]).unwrap();

        assert!(controller.document.capture_regions.is_empty());
        assert!(
            controller
                .presentation_document()
                .capture_regions
                .is_empty()
        );
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            vec![implicit]
        );
        assert_eq!(
            controller.finalize(EditorFinalizeAction::Copy).unwrap(),
            ControllerAction::Finalize(EditorFinalizeAction::Copy)
        );
        assert_eq!(
            controller.finalization_document().unwrap().capture_regions[0].rect,
            implicit
        );

        let explicit = CoreRect::from_xywh(10.0, 20.0, 30.0, 40.0).unwrap();
        controller.document.add_region(explicit).unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            vec![explicit]
        );
        let finalized = controller.finalization_document().unwrap();
        assert_eq!(finalized.capture_regions.len(), 1);
        assert_eq!(finalized.capture_regions[0].rect, explicit);

        controller.document.capture_regions.clear();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            vec![implicit]
        );
        assert_eq!(
            controller.finalization_document().unwrap().capture_regions[0].rect,
            implicit
        );
    }

    fn desktop_controller() -> (EditorController, Vec<CoreRect<GlobalLogical>>) {
        let screens = vec![
            CoreRect::from_xywh(-220.0, -20.0, 200.0, 160.0).unwrap(),
            CoreRect::from_xywh(0.0, 0.0, 240.0, 180.0).unwrap(),
            CoreRect::from_xywh(240.0, 40.0, 120.0, 180.0).unwrap(),
        ];
        (
            EditorController::new_with_capture_regions(&Config::default(), screens.clone())
                .unwrap(),
            screens,
        )
    }

    #[test]
    fn new_capture_reveals_and_finalizes_all_screens_for_every_action() {
        for action in [
            EditorFinalizeAction::Copy,
            EditorFinalizeAction::Save,
            EditorFinalizeAction::Pin,
        ] {
            let (mut controller, screens) = desktop_controller();
            assert_eq!(
                controller.presentation_undimmed_regions(&controller.presentation_document()),
                screens
            );
            assert_eq!(controller.displayed_regions(), screens);
            assert!(
                controller
                    .presentation_document()
                    .capture_regions
                    .is_empty()
            );
            assert_eq!(
                controller.finalize(action).unwrap(),
                ControllerAction::Finalize(action)
            );
            let finalized = controller.finalization_document().unwrap();
            assert_eq!(
                finalized
                    .capture_regions
                    .iter()
                    .map(|region| region.rect)
                    .collect::<Vec<_>>(),
                screens
            );
            assert_eq!(
                controller
                    .into_render_snapshot()
                    .capture_regions
                    .iter()
                    .map(|region| region.rect)
                    .collect::<Vec<_>>(),
                screens
            );
        }
    }

    #[test]
    fn manual_region_mode_starts_dimmed_and_requires_an_explicit_region() {
        let mut config = Config::default();
        config.capture.select_all_screens_by_default = false;
        let screen = CoreRect::from_xywh(-200., 0., 200., 150.).unwrap();
        let mut c = EditorController::new_with_capture_regions(&config, vec![screen]).unwrap();
        assert!(c.displayed_regions().is_empty());
        assert!(
            c.presentation_undimmed_regions(&c.presentation_document())
                .is_empty()
        );
        assert!(
            c.finalization_document()
                .unwrap()
                .capture_regions
                .is_empty()
        );
        for action in [
            EditorFinalizeAction::Copy,
            EditorFinalizeAction::Save,
            EditorFinalizeAction::Pin,
        ] {
            assert_eq!(c.finalize(action).unwrap(), ControllerAction::Instruction);
        }
        let point = Point::new(-100., 50.);
        c.pointer_press(point).unwrap();
        c.pointer_release(point).unwrap();
        assert_eq!(c.document.capture_regions[0].rect, screen);
        assert_eq!(
            c.finalize(EditorFinalizeAction::Copy).unwrap(),
            ControllerAction::Finalize(EditorFinalizeAction::Copy)
        );
        c.undo().unwrap();
        assert!(
            c.presentation_undimmed_regions(&c.presentation_document())
                .is_empty()
        );
        assert!(c.into_render_snapshot().capture_regions.is_empty());
    }

    #[test]
    fn shift_click_extends_last_selected_region_as_one_undoable_edit() {
        let (mut c, _) = desktop_controller();
        let first_bounds = CoreRect::from_xywh(-120., 30., 20., 20.).unwrap();
        let last_bounds = CoreRect::from_xywh(-60., 30., 10., 10.).unwrap();
        let hovered = CoreRect::from_xywh(-110., 60., 20., 20.).unwrap();
        let first = c.document.add_region(first_bounds).unwrap();
        let last = c.document.add_region(last_bounds).unwrap();
        c.document
            .selection
            .select_region(first, SelectionMode::Replace);
        c.document.selection.select_region(last, SelectionMode::Add);
        c.set_region_targets(vec![cookie_cutter_editor_protocol::RegionTarget {
            sibling_group: None,
            section: true,
            bounds: hovered,
            hit_bounds: hovered,
        }]);
        c.document.set_active_tool(ToolKind::Region);
        c.set_modifiers(InteractionModifiers {
            shift: true,
            ..Default::default()
        });
        let point = Point::new(-100., 70.);
        c.route_pointer_press(point, None).unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
        c.route_pointer_release(point, None).unwrap();
        let extended = CoreRect::from_xywh(-110., 30., 60., 50.).unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, extended);
        assert_eq!(c.document.region(first).unwrap().rect, first_bounds);
        assert_eq!(c.document.capture_regions.len(), 2);
        assert_eq!(c.document.selection.region_ids, vec![first, last]);
        c.undo().unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
        c.redo().unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, extended);
        // An already enclosed target does not add a redundant undo entry.
        c.route_pointer_press(point, None).unwrap();
        c.route_pointer_release(point, None).unwrap();
        c.undo().unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
        // Dragging away and back cancels the click; abort also leaves it intact.
        c.route_pointer_press(point, None).unwrap();
        c.route_pointer_motion(Point::new(-80., 70.), None).unwrap();
        c.route_pointer_release(point, None).unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
        c.route_pointer_press(point, None).unwrap();
        c.abort_pointer();
        c.route_pointer_release(point, None).unwrap();
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
        // Selection order, not creation order, determines which region grows.
        c.document
            .selection
            .select_region(first, SelectionMode::Replace);
        c.route_pointer_press(point, None).unwrap();
        c.route_pointer_release(point, None).unwrap();
        assert_eq!(
            c.document.region(first).unwrap().rect,
            CoreRect::from_xywh(-120., 30., 30., 50.).unwrap()
        );
        assert_eq!(c.document.region(last).unwrap().rect, last_bounds);
    }

    #[test]
    fn shift_click_without_a_selected_region_uses_normal_target_selection() {
        let (mut c, _) = desktop_controller();
        let bounds = CoreRect::from_xywh(-120., 30., 40., 40.).unwrap();
        c.set_region_targets(vec![cookie_cutter_editor_protocol::RegionTarget {
            sibling_group: None,
            section: true,
            bounds,
            hit_bounds: bounds,
        }]);
        c.document.set_active_tool(ToolKind::Region);
        c.set_modifiers(InteractionModifiers {
            shift: true,
            ..Default::default()
        });
        let point = Point::new(-100., 50.);
        c.route_pointer_press(point, None).unwrap();
        c.route_pointer_release(point, None).unwrap();
        assert_eq!(c.document.capture_regions.len(), 1);
        assert_eq!(c.document.capture_regions[0].rect, bounds);
    }

    #[test]
    fn region_click_selects_section_and_alt_selects_whole_window() {
        for alt in [false, true] {
            let (mut controller, _) = desktop_controller();
            let window = cookie_cutter_core::Rect::from_xywh(-120., 30., 80., 70.).unwrap();
            let section = cookie_cutter_core::Rect::from_xywh(-120., 30., 40., 70.).unwrap();
            controller.set_region_targets(vec![
                cookie_cutter_editor_protocol::RegionTarget {
                    sibling_group: None,
                    section: true,
                    bounds: section,
                    hit_bounds: section,
                },
                cookie_cutter_editor_protocol::RegionTarget {
                    sibling_group: None,
                    section: false,
                    bounds: window,
                    hit_bounds: window,
                },
            ]);
            controller.document.set_active_tool(ToolKind::Region);
            controller.set_modifiers(InteractionModifiers {
                alt,
                ..InteractionModifiers::default()
            });
            controller.pointer_press(Point::new(-100., 50.)).unwrap();
            controller.pointer_release(Point::new(-100., 50.)).unwrap();
            assert_eq!(
                controller.document.capture_regions[0].rect,
                if alt { window } else { section }
            );
            assert!(!controller.document.selection.region_ids.is_empty());
            controller.undo().unwrap();
            assert!(controller.document.capture_regions.is_empty());
        }
    }
    #[test]
    fn late_targets_preserve_an_active_click_and_existing_regions() {
        let (mut controller, _) = desktop_controller();
        let window = cookie_cutter_core::Rect::from_xywh(-120., 30., 80., 70.).unwrap();
        let section = cookie_cutter_core::Rect::from_xywh(-115., 35., 40., 40.).unwrap();
        let target = |bounds, section| cookie_cutter_editor_protocol::RegionTarget {
            sibling_group: None,
            bounds,
            hit_bounds: bounds,
            section,
        };
        controller.document.set_active_tool(ToolKind::Region);
        controller.set_region_targets(vec![target(window, false)]);
        controller.pointer_press(Point::new(-100., 50.)).unwrap();
        controller.set_region_targets(vec![target(section, true), target(window, false)]);
        controller.pointer_release(Point::new(-100., 50.)).unwrap();
        assert_eq!(controller.document.capture_regions[0].rect, window);
        let before = controller.document.capture_regions.clone();
        controller.set_region_targets(vec![target(section, true), target(window, false)]);
        assert_eq!(controller.document.capture_regions, before);
        controller.undo().unwrap();
        controller.pointer_press(Point::new(-100., 50.)).unwrap();
        controller.pointer_release(Point::new(-100., 50.)).unwrap();
        assert_eq!(controller.document.capture_regions[0].rect, section);
    }
    #[test]
    fn region_window_click_and_drag_share_geometry_without_changing_select() {
        let (mut controller, screens) = desktop_controller();
        let window = cookie_cutter_core::Rect::from_xywh(-120., 30., 80., 70.).unwrap();
        controller.set_region_targets(vec![cookie_cutter_editor_protocol::RegionTarget {
            sibling_group: None,
            section: false,
            bounds: window,
            hit_bounds: window,
        }]);
        controller.document.set_active_tool(ToolKind::Region);
        controller.pointer_press(Point::new(-100., 50.)).unwrap();
        controller.pointer_release(Point::new(-99., 51.)).unwrap();
        assert_eq!(controller.document.capture_regions[0].rect, window);
        controller.undo().unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            screens
        );
        controller.redo().unwrap();
        assert_eq!(
            controller.finalization_document().unwrap().capture_regions[0].rect,
            window
        );
        controller.undo().unwrap();
        controller.pointer_press(Point::new(-100., 50.)).unwrap();
        controller.pointer_motion(Point::new(-60., 80.)).unwrap();
        controller.pointer_release(Point::new(-60., 80.)).unwrap();
        assert_eq!(
            controller.document.capture_regions[0].rect,
            cookie_cutter_core::Rect::from_xywh(-100., 50., 40., 30.).unwrap()
        );
        controller.undo().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);
        controller.pointer_press(Point::new(-100., 50.)).unwrap();
        controller.pointer_release(Point::new(-100., 50.)).unwrap();
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn area_click_selects_its_screen_and_undo_restores_the_whole_desktop() {
        let (mut controller, screens) = desktop_controller();
        controller.document.set_active_tool(ToolKind::Region);
        controller.pointer_press(Point::new(-110.0, 40.0)).unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            screens
        );
        controller
            .pointer_release(Point::new(-108.0, 41.0))
            .unwrap();
        assert_eq!(controller.document.capture_regions.len(), 1);
        assert_eq!(controller.document.capture_regions[0].rect, screens[0]);
        assert_eq!(
            controller.document.selection.region_ids,
            vec![controller.document.capture_regions[0].id]
        );
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            vec![screens[0]]
        );
        controller.undo().unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            screens
        );
        controller.redo().unwrap();
        assert_eq!(
            controller.finalization_document().unwrap().capture_regions[0].rect,
            screens[0]
        );
        controller.document.selection.select_region(
            controller.document.capture_regions[0].id,
            SelectionMode::Replace,
        );
        controller.key_press(EditorKey::Delete).unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            screens
        );
    }

    #[test]
    fn area_drag_keeps_its_rectangle_and_empty_space_click_adds_another_screen() {
        let (mut controller, screens) = desktop_controller();
        controller.document.set_active_tool(ToolKind::Region);
        controller.pointer_press(Point::new(40.0, 40.0)).unwrap();
        controller.pointer_motion(Point::new(80.0, 90.0)).unwrap();
        controller.pointer_release(Point::new(80.0, 90.0)).unwrap();
        let area = CoreRect::from_xywh(40.0, 40.0, 40.0, 50.0).unwrap();
        assert_eq!(controller.document.capture_regions[0].rect, area);
        controller.pointer_press(Point::new(300.0, 100.0)).unwrap();
        controller
            .pointer_release(Point::new(300.0, 100.0))
            .unwrap();
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            vec![area, screens[2]]
        );
        assert_eq!(
            controller
                .finalization_document()
                .unwrap()
                .capture_regions
                .len(),
            2
        );
    }

    #[test]
    fn cancelled_gestures_pointer_tool_and_monitor_gaps_do_not_select_a_screen() {
        let (mut controller, screens) = desktop_controller();
        controller.document.set_active_tool(ToolKind::Region);
        controller.pointer_press(Point::new(100.0, 100.0)).unwrap();
        controller.abort_pointer();
        controller
            .pointer_release(Point::new(100.0, 100.0))
            .unwrap();
        assert!(controller.document.capture_regions.is_empty());
        controller.pointer_press(Point::new(-10.0, 50.0)).unwrap();
        controller.pointer_release(Point::new(-10.0, 50.0)).unwrap();
        assert!(controller.document.capture_regions.is_empty());
        controller.document.set_active_tool(ToolKind::Pointer);
        controller.pointer_press(Point::new(100.0, 100.0)).unwrap();
        controller
            .pointer_release(Point::new(100.0, 100.0))
            .unwrap();
        assert!(controller.document.capture_regions.is_empty());
        assert_eq!(
            controller.presentation_undimmed_regions(&controller.presentation_document()),
            screens
        );
    }

    #[test]
    fn dragging_away_and_back_does_not_turn_into_a_region_click() {
        let (mut controller, _) = desktop_controller();
        controller.document.set_active_tool(ToolKind::Region);
        let anchor = Point::new(100.0, 100.0);
        controller.pointer_press(anchor).unwrap();
        controller.pointer_motion(Point::new(150.0, 140.0)).unwrap();
        controller.pointer_release(anchor).unwrap();
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn newly_placed_regions_can_move_and_resize_with_region_tool() {
        for click_window in [false, true] {
            let (mut controller, _) = desktop_controller();
            let original = CoreRect::from_xywh(10., 10., 170., 130.).unwrap();
            controller.document.set_active_tool(ToolKind::Region);
            if click_window {
                controller.set_region_targets(vec![cookie_cutter_editor_protocol::RegionTarget {
                    sibling_group: None,
                    section: false,
                    bounds: original,
                    hit_bounds: original,
                }]);
                controller.pointer_press(Point::new(50., 50.)).unwrap();
                controller.pointer_release(Point::new(50., 50.)).unwrap();
            } else {
                controller.pointer_press(original.min).unwrap();
                controller.pointer_release(original.max).unwrap();
            }
            let id = controller.document.capture_regions[0].id;
            assert_eq!(controller.document.selection.region_ids, [id]);
            controller.pointer_press(Point::new(70., 60.)).unwrap();
            controller.pointer_motion(Point::new(90., 90.)).unwrap();
            controller.pointer_release(Point::new(90., 90.)).unwrap();
            let moved = original.translated(20., 30.).unwrap();
            assert_eq!(controller.document.region(id).unwrap().rect, moved);
            assert_eq!(controller.document.capture_regions.len(), 1);
            assert_eq!(controller.document.active_tool, ToolKind::Region);
            controller.undo().unwrap();
            assert_eq!(controller.document.region(id).unwrap().rect, original);
            controller.redo().unwrap();
            let corner = Point::new(moved.max.x + 30., moved.max.y + 20.);
            controller.pointer_press(moved.max).unwrap();
            controller.pointer_motion(corner).unwrap();
            controller.pointer_release(corner).unwrap();
            assert_eq!(controller.document.region(id).unwrap().rect.max, corner);
            controller.undo().unwrap();
            assert_eq!(controller.document.region(id).unwrap().rect, moved);
            controller.route_pointer_resize_press(moved.max).unwrap();
            controller.route_pointer_motion(corner, None).unwrap();
            controller.route_pointer_release(corner, None).unwrap();
            assert_eq!(controller.document.region(id).unwrap().rect.max, corner);
            assert_eq!(controller.document.capture_regions.len(), 1);
            assert_eq!(controller.document.active_tool, ToolKind::Region);
            // Starting outside still creates another region, even across the old one.
            controller.pointer_press(Point::new(300., 200.)).unwrap();
            controller.pointer_release(Point::new(100., 100.)).unwrap();
            assert_eq!(controller.document.capture_regions.len(), 2);
            assert_eq!(
                controller.document.selection.region_ids,
                [controller.document.capture_regions[1].id]
            );
        }
    }

    #[test]
    fn region_tool_draws_over_unselected_regions_without_picking_them() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Region);
        let original = controller.document.capture_regions[0].clone();
        controller.pointer_press(Point::new(20., 20.)).unwrap();
        controller.pointer_release(Point::new(80., 80.)).unwrap();
        assert_eq!(controller.document.capture_regions.len(), 2);
        assert_eq!(controller.document.capture_regions[0], original);
        assert_eq!(
            controller.document.capture_regions[1].rect,
            CoreRect::from_xywh(20., 20., 60., 60.).unwrap()
        );
    }

    #[test]
    fn drawing_over_unselected_content_creates_and_selects_a_new_mark() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Step);
        controller.pointer_press(Point::new(50., 50.)).unwrap();
        controller.pointer_release(Point::new(50., 50.)).unwrap();
        let first = controller.document.scene_objects[0].clone();
        assert_eq!(controller.document.selection.object_ids, vec![first.id]);
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Step))
            .unwrap();
        controller.pointer_press(Point::new(50., 50.)).unwrap();
        controller.pointer_release(Point::new(50., 50.)).unwrap();
        assert_eq!(controller.document.scene_objects.len(), 2);
        assert_eq!(controller.document.scene_objects[0], first);
        assert_eq!(
            controller.document.selection.object_ids,
            vec![controller.document.scene_objects[1].id]
        );
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
            .unwrap();
        controller.pointer_press(Point::new(50., 50.)).unwrap();
        controller.pointer_release(Point::new(50., 50.)).unwrap();
        assert_eq!(controller.document.selection.object_ids.len(), 1);
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Pencil))
            .unwrap();
        assert!(controller.document.selection.object_ids.is_empty());
    }

    #[test]
    fn restoring_held_select_preserves_object_and_region_selections() {
        for previous_tool in [ToolKind::Rectangle, ToolKind::Pencil, ToolKind::Region] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(ToolKind::Rectangle);
            controller.pointer_press(Point::new(100.0, 100.0)).unwrap();
            controller
                .pointer_release(Point::new(200.0, 200.0))
                .unwrap();
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
                .unwrap();
            for select_region in [false, true] {
                if select_region {
                    let id = controller.document.capture_regions[0].id;
                    controller
                        .document
                        .selection
                        .select_region(id, SelectionMode::Replace);
                }
                let selection = controller.document.selection.clone();
                assert!(!selection.object_ids.is_empty() || !selection.region_ids.is_empty());
                controller.restore_tool(previous_tool).unwrap();
                assert_eq!(controller.document.active_tool, previous_tool);
                assert_eq!(controller.document.selection, selection);
            }
        }
    }

    #[test]
    fn newly_drawn_objects_rotate_with_their_drawing_tool_and_after_held_select() {
        for tool in [
            ToolKind::Rectangle,
            ToolKind::Pencil,
            ToolKind::Brush,
            ToolKind::Arrow,
        ] {
            for held_select in [false, true] {
                let mut controller = controller_with_region();
                controller.document.set_active_tool(tool);
                controller.pointer_press(Point::new(100.0, 100.0)).unwrap();
                controller.pointer_motion(Point::new(200.0, 200.0)).unwrap();
                controller
                    .pointer_release(Point::new(200.0, 200.0))
                    .unwrap();
                let original = controller.document.scene_objects[0].clone();
                if held_select {
                    controller
                        .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
                        .unwrap();
                    controller.restore_tool(tool).unwrap();
                }
                let corners =
                    cookie_cutter_core::selection_geometry::object_selection_outline_points(
                        &original,
                    );
                let center = Point::<GlobalLogical>::new(
                    corners[0].x.midpoint(corners[2].x),
                    corners[0].y.midpoint(corners[2].y),
                );
                let anchor = Point::new(corners[0].x - 12.0, corners[0].y - 12.0);
                let target = Point::new(
                    center.x + center.y - anchor.y,
                    center.y + anchor.x - center.x,
                );
                controller.pointer_press(anchor).unwrap();
                assert!(
                    controller.rotating_objects(),
                    "{tool:?}, held_select={held_select}"
                );
                controller.set_modifiers(InteractionModifiers {
                    shift: true,
                    ..InteractionModifiers::default()
                });
                controller.pointer_motion(target).unwrap();
                assert_eq!(controller.document.scene_objects[0], original);
                let preview = controller.presentation_document();
                assert_close(preview.scene_objects[0].transform.xx, 0.0);
                assert_close(preview.scene_objects[0].transform.yx, 1.0);
                controller.pointer_release(target).unwrap();
                assert!(!controller.rotating_objects());
                assert_eq!(controller.document.active_tool, tool);
                assert_eq!(controller.document.selection.object_ids, vec![original.id]);
                assert_eq!(controller.document.scene_objects.len(), 1);
                let rotated = controller.document.scene_objects[0].clone();
                controller.undo().unwrap();
                assert_eq!(controller.document.scene_objects[0], original);
                controller.redo().unwrap();
                assert_eq!(controller.document.scene_objects[0], rotated);
            }
        }
    }

    #[test]
    fn newly_placed_objects_can_move_resize_and_undo_with_the_drawing_tool() {
        for tool in [ToolKind::Rectangle, ToolKind::Pencil, ToolKind::Brush] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            controller.pointer_press(Point::new(10., 10.)).unwrap();
            controller.pointer_motion(Point::new(110., 110.)).unwrap();
            controller.pointer_release(Point::new(110., 110.)).unwrap();
            let original = controller.document.scene_objects[0].clone();
            let grab = if tool == ToolKind::Rectangle {
                Point::new(35., 10.)
            } else {
                Point::new(35., 35.)
            };
            let moved = Point::new(grab.x + 20., grab.y + 30.);
            controller.pointer_press(grab).unwrap();
            controller.pointer_motion(moved).unwrap();
            controller.pointer_release(moved).unwrap();
            assert_eq!(controller.document.scene_objects.len(), 1, "{tool:?}");
            assert_eq!(controller.document.active_tool, tool);
            assert_close(
                controller.document.scene_objects[0].transform.tx,
                original.transform.tx + 20.,
            );
            assert_close(
                controller.document.scene_objects[0].transform.ty,
                original.transform.ty + 30.,
            );
            controller.undo().unwrap();
            assert_eq!(controller.document.scene_objects[0], original);
            controller.redo().unwrap();
            let before_resize = controller.document.scene_objects[0].clone();
            let corner = before_resize.global_bounds().max;
            let resized = Point::new(corner.x + 40., corner.y + 40.);
            controller.pointer_press(corner).unwrap();
            controller.pointer_motion(resized).unwrap();
            controller.pointer_release(resized).unwrap();
            assert_eq!(controller.document.scene_objects.len(), 1);
            assert_ne!(
                controller.document.scene_objects[0].global_bounds(),
                before_resize.global_bounds()
            );
            controller.undo().unwrap();
            assert_eq!(controller.document.scene_objects[0], before_resize);
            controller.route_pointer_resize_press(corner).unwrap();
            controller.route_pointer_motion(resized, None).unwrap();
            controller.route_pointer_release(resized, None).unwrap();
            assert_ne!(
                controller.document.scene_objects[0].global_bounds(),
                before_resize.global_bounds()
            );
            assert_eq!(controller.document.active_tool, tool);
            // Empty canvas still creates the next mark, selecting only that mark.
            controller.pointer_press(Point::new(300., 300.)).unwrap();
            controller.pointer_motion(Point::new(400., 400.)).unwrap();
            controller.pointer_release(Point::new(400., 400.)).unwrap();
            assert_eq!(controller.document.scene_objects.len(), 2);
            assert_eq!(
                controller.document.selection.object_ids,
                [controller.document.scene_objects[1].id]
            );
        }
    }

    #[test]
    fn newly_placed_step_and_arrow_handles_work_without_select() {
        for tool in [ToolKind::Step, ToolKind::Arrow] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            controller.pointer_press(Point::new(50., 50.)).unwrap();
            controller.pointer_release(Point::new(150., 100.)).unwrap();
            let original = controller.document.scene_objects[0].clone();
            let grab = match &original.payload {
                SceneObjectPayload::Step(_) => controller
                    .interaction
                    .step_start_handle(&controller.document)
                    .unwrap(),
                SceneObjectPayload::Arrow(arrow) => original.transform.transform_point(arrow.end),
                _ => unreachable!(),
            };
            let end = Point::new(grab.x + 60., grab.y + 60.);
            controller.pointer_press(grab).unwrap();
            controller.pointer_motion(end).unwrap();
            controller.pointer_release(end).unwrap();
            assert_eq!(controller.document.scene_objects.len(), 1);
            assert_ne!(controller.document.scene_objects[0], original);
            assert_eq!(controller.document.active_tool, tool);
            controller.undo().unwrap();
            assert_eq!(controller.document.scene_objects[0], original);
        }
    }

    #[test]
    fn selected_text_can_reenter_editing_with_text_tool() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10., 10.)).unwrap();
        controller.pointer_release(Point::new(10., 10.)).unwrap();
        controller.insert_text("hello world").unwrap();
        controller.finish_text_editing().unwrap();
        let original = controller.document.scene_objects[0].clone();
        let bounds = original.global_bounds();
        controller
            .route_pointer_double_click(Point::new(bounds.min.x + 20., bounds.min.y + 10.), None)
            .unwrap();
        assert!(controller.is_editing_text());
        assert_eq!(controller.document.active_tool, ToolKind::Text);
        assert_eq!(controller.document.scene_objects.len(), 1);
    }

    #[test]
    fn profile_switch_changes_future_marks_without_restyling_existing_objects() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Step);
        controller.pointer_press(Point::new(50., 50.)).unwrap();
        controller.pointer_release(Point::new(50., 50.)).unwrap();
        let original = controller.document.scene_objects[0].clone();
        let history = controller.document.history_depth();
        let mut profile = Config::default().profiles.tools()[0].clone();
        profile.step.diameter = 40.;
        controller.select_profile(1, profile.clone()).unwrap();
        assert_eq!(controller.document.scene_objects[0], original);
        assert_eq!(controller.document.history_depth(), history);
        assert!(controller.document.selection.object_ids.is_empty());
        assert_eq!(controller.active_tool(), ToolKind::Step);
        controller.pointer_press(Point::new(100., 100.)).unwrap();
        controller.pointer_release(Point::new(100., 100.)).unwrap();
        let next = &controller.document.scene_objects[1];
        assert_close(next.global_bounds().width(), 40.);
        assert_ne!(next.payload, original.payload);
        controller
            .select_profile(10, cookie_cutter_core::config::ToolDefaults::default())
            .unwrap();
        assert_eq!(controller.tool_defaults, profile);
    }

    #[test]
    fn placed_steps_resume_each_profile_and_reset_with_a_new_capture() {
        let config = Config::default();
        let profiles = config.profiles.tools();
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Step);
        for (index, (profile, expected)) in [(0, 1), (1, 1), (9, 1), (1, 2), (0, 2), (9, 2)]
            .into_iter()
            .enumerate()
        {
            let tools = if profile == 0 {
                config.tools.clone()
            } else {
                profiles[usize::from(profile - 1)].clone()
            };
            controller.select_profile(profile, tools).unwrap();
            let point = Point::new(30. + f64::from(u32::try_from(index).unwrap()) * 40., 50.);
            controller.pointer_press(point).unwrap();
            controller.pointer_release(point).unwrap();
            let SceneObjectPayload::Step(step) = &controller.document.scene_objects[index].payload
            else {
                panic!("expected step")
            };
            assert_eq!((step.profile, step.label), (profile, expected));
        }
        controller.select_profile(0, config.tools.clone()).unwrap();
        controller.undo().unwrap();
        assert_eq!(controller.document.next_step_number(), 3);
        controller.select_profile(9, profiles[8].clone()).unwrap();
        assert_eq!(controller.document.next_step_number(), 2);
        controller.redo().unwrap();
        assert_eq!(controller.document.next_step_number(), 3);
        let mut fresh = EditorController::new(&config).unwrap();
        for profile in 0..=9 {
            fresh.select_profile(profile, config.tools.clone()).unwrap();
            assert_eq!(fresh.document.next_step_number(), 1);
        }
    }

    #[test]
    fn selected_step_size_keeps_center_and_is_one_undoable_edit() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Step);
        controller.pointer_press(Point::new(50., 50.)).unwrap();
        controller.pointer_release(Point::new(50., 50.)).unwrap();
        let original = controller.document.scene_objects[0].clone();
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
            .unwrap();
        controller
            .document
            .selection
            .select_object(original.id, SelectionMode::Replace);
        let mut d = controller.tool_defaults.clone();
        d.step.diameter *= 2.;
        let history = controller.document.history_depth().0;
        controller
            .update_selected_object_defaults(original.id, d.clone())
            .unwrap();
        let resized = controller.document.object(original.id).unwrap();
        assert_close(resized.global_bounds().width(), d.step.diameter);
        assert_close(
            resized
                .global_bounds()
                .min
                .x
                .midpoint(resized.global_bounds().max.x),
            50.,
        );
        assert_eq!(controller.document.history_depth().0, history + 1);
        controller.undo().unwrap();
        assert_eq!(controller.document.object(original.id).unwrap(), &original);
    }

    #[test]
    fn full_live_stroke_matches_committed_payload_for_every_freehand_tool() {
        for tool in [ToolKind::Pencil, ToolKind::Brush, ToolKind::Eraser] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            controller.pointer_press(Point::new(10., 10.)).unwrap();
            controller.pointer_motion(Point::new(50., 70.)).unwrap();
            controller.pointer_motion(Point::new(90., 10.)).unwrap();
            let live = controller.presentation_document().scene_objects;
            controller.pointer_release(Point::new(90., 10.)).unwrap();
            assert_eq!(controller.document.scene_objects, live, "{tool:?}");
        }
    }

    #[test]
    fn selected_object_properties_update_creation_defaults_and_the_next_mark() {
        let mut controller = controller_with_region();
        let object = build_tool_prototype(
            ToolKind::Rectangle,
            &controller.tool_defaults,
            &controller.document,
            Point::new(10.0, 10.0),
        )
        .unwrap();
        let object_id = controller.document.add_object(object).unwrap();
        controller
            .document
            .selection
            .select_object(object_id, SelectionMode::Replace);

        let mut edited = controller.tool_defaults.clone();
        edited.rectangle.stroke_width = 11.0;
        edited.rectangle.stroke_color = HexColor("#123456".to_owned());

        assert_eq!(
            controller
                .update_selected_object_defaults(object_id, edited)
                .unwrap(),
            ControllerAction::Redraw
        );
        let SceneObjectPayload::Rectangle(shape) =
            &controller.document.object(object_id).unwrap().payload
        else {
            panic!("rectangle payload changed kind");
        };
        assert_eq!(shape.stroke_width.to_bits(), 11.0_f64.to_bits());
        assert_eq!(
            shape.stroke_color.red.to_bits(),
            (f32::from(0x12_u8) / 255.0).to_bits()
        );
        assert_eq!(
            controller.tool_defaults.rectangle.stroke_color,
            HexColor("#123456".to_owned())
        );
        assert!(controller.document.undo().unwrap());
        let SceneObjectPayload::Rectangle(shape) =
            &controller.document.object(object_id).unwrap().payload
        else {
            panic!("rectangle payload changed kind");
        };
        assert_eq!(
            shape.stroke_width.to_bits(),
            Config::default().tools.rectangle.stroke_width.to_bits()
        );
        // Undo restores the object, but the user's latest tool settings persist.
        controller
            .activate_toolbar(ToolbarItem::Tool(ToolKind::Rectangle))
            .unwrap();
        controller.pointer_press(Point::new(80., 80.)).unwrap();
        controller.pointer_release(Point::new(120., 120.)).unwrap();
        let SceneObjectPayload::Rectangle(next) =
            &controller.document.scene_objects.last().unwrap().payload
        else {
            panic!("rectangle");
        };
        assert_close(next.stroke_width, 11.);
        assert_eq!(
            next.stroke_color,
            super::parse_color(
                &HexColor("#123456".into()),
                controller.tool_defaults.rectangle.stroke_opacity
            )
            .unwrap()
        );
    }

    #[test]
    fn choosing_a_drawing_tool_leaves_selected_property_editing_mode() {
        let mut controller = controller_with_region();
        let object = build_tool_prototype(
            ToolKind::Rectangle,
            &controller.tool_defaults,
            &controller.document,
            Point::new(10.0, 10.0),
        )
        .unwrap();
        let object_id = controller.document.add_object(object).unwrap();
        controller
            .document
            .selection
            .select_object(object_id, SelectionMode::Replace);

        assert_eq!(
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
                .unwrap(),
            ControllerAction::ToolbarRedraw
        );
        assert_eq!(controller.document.selection.object_ids, [object_id]);

        assert_eq!(
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Rectangle))
                .unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.document.selection.object_ids.is_empty());
    }

    #[test]
    fn object_selection_shortcuts_ignore_capture_regions() {
        let mut controller = controller_with_region();
        assert_eq!(
            controller.select_all_objects().unwrap(),
            ControllerAction::None
        );
        controller.document.set_active_tool(ToolKind::Pointer);
        let region = controller.document.capture_regions[0].id;
        let mut first = build_tool_prototype(
            ToolKind::Rectangle,
            &controller.tool_defaults,
            &controller.document,
            Point::new(10.0, 10.0),
        )
        .unwrap();
        first.transform.tx = 10.0;
        first.transform.ty = 10.0;
        let first = controller.document.add_object(first).unwrap();
        let mut second = build_tool_prototype(
            ToolKind::Ellipse,
            &controller.tool_defaults,
            &controller.document,
            Point::new(50.0, 10.0),
        )
        .unwrap();
        second.transform.tx = 50.0;
        second.transform.ty = 10.0;
        let second = controller.document.add_object(second).unwrap();
        controller
            .document
            .selection
            .select_region(region, SelectionMode::Replace);

        assert_eq!(
            controller.select_all_objects().unwrap(),
            ControllerAction::MetadataRedraw
        );
        assert!(controller.document.selection.region_ids.is_empty());
        assert_eq!(controller.document.selection.object_ids, [first, second]);

        controller
            .document
            .selection
            .select_object(first, SelectionMode::Replace);
        assert_eq!(
            controller.invert_object_selection().unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.document.selection.region_ids.is_empty());
        assert_eq!(controller.document.selection.object_ids, [second]);
    }

    #[test]
    fn copy_paste_cut_and_duplicate_operate_on_selected_tool_results() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Pointer);
        let mut source = build_tool_prototype(
            ToolKind::Rectangle,
            &controller.tool_defaults,
            &controller.document,
            Point::new(10.0, 10.0),
        )
        .unwrap();
        source.transform.tx = 10.0;
        source.transform.ty = 20.0;
        let source_id = controller.document.add_object(source.clone()).unwrap();
        let mut second = build_tool_prototype(
            ToolKind::Ellipse,
            &controller.tool_defaults,
            &controller.document,
            Point::new(50.0, 20.0),
        )
        .unwrap();
        second.transform.tx = 50.0;
        second.transform.ty = 20.0;
        let second_id = controller.document.add_object(second).unwrap();
        controller
            .document
            .selection
            .select_object(source_id, SelectionMode::Replace);
        controller
            .document
            .selection
            .select_object(second_id, SelectionMode::Add);

        assert_eq!(controller.copy_selected().unwrap(), ControllerAction::None);
        let history_before_paste = controller.document.history_depth().0;
        assert_eq!(controller.paste().unwrap(), ControllerAction::Redraw);
        assert_eq!(
            controller.document.history_depth().0,
            history_before_paste + 1
        );
        assert_eq!(controller.document.scene_objects.len(), 4);
        assert_eq!(controller.document.selection.object_ids.len(), 2);
        let pasted_id = controller.document.selection.object_ids[0];
        let pasted = controller.document.object(pasted_id).unwrap();
        assert_ne!(pasted.id, source_id);
        assert_eq!(pasted.payload, source.payload);
        assert_close(pasted.transform.tx, 20.0);
        assert_close(pasted.transform.ty, 30.0);

        assert_eq!(
            controller.duplicate_selected().unwrap(),
            ControllerAction::Redraw
        );
        assert_eq!(controller.document.scene_objects.len(), 6);
        assert_eq!(controller.document.selection.object_ids.len(), 2);
        let duplicate = controller
            .document
            .object(controller.document.selection.object_ids[0])
            .unwrap();
        assert_close(duplicate.transform.tx, 30.0);
        assert_close(duplicate.transform.ty, 40.0);

        assert_eq!(controller.cut_selected().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.scene_objects.len(), 4);
        assert_eq!(controller.paste().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.scene_objects.len(), 6);
        assert_eq!(controller.document.selection.object_ids.len(), 2);
        let restored = controller
            .document
            .object(controller.document.selection.object_ids[0])
            .unwrap();
        assert_close(restored.transform.tx, 40.0);
        assert_close(restored.transform.ty, 50.0);
    }

    #[test]
    fn active_text_properties_reflow_without_closing_native_editing() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(60.0, 40.0)).unwrap();
        controller
            .replace_active_text_from_ui("first\nsecond", "first\nsecond".len())
            .unwrap();
        let object_id = controller.editing_object().unwrap();
        assert_eq!(controller.document.selection.object_ids, vec![object_id]);
        let mut edited = controller.tool_defaults.clone();
        edited.text.alignment = TextAlignment::Right;
        edited.text.weight = TextWeight::Bold;

        assert_eq!(
            controller
                .update_selected_object_defaults(object_id, edited)
                .unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.is_editing_text());
        let SceneObjectPayload::Text(text) =
            &controller.document.object(object_id).unwrap().payload
        else {
            panic!("text payload changed kind");
        };
        assert_eq!(text.text, "first\nsecond");
        assert_eq!(text.alignment, TextAlignment::Right);
        assert_eq!(text.weight, TextWeight::Bold);
    }

    fn freehand_samples(object: &SceneObject) -> &[StrokeSample] {
        match &object.payload {
            SceneObjectPayload::Pencil(pencil) => &pencil.samples,
            SceneObjectPayload::Brush(brush) => &brush.samples,
            SceneObjectPayload::Eraser { samples, .. } => samples,
            payload => panic!("expected a freehand object, got {payload:?}"),
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1.0e-10,
            "{actual} != {expected}"
        );
    }

    fn shaped_click(
        object: &SceneObject,
        requested: TextCaretPosition,
        maximum_text_bytes: usize,
    ) -> Option<(
        Point<GlobalLogical>,
        TextCaretPosition,
        cookie_cutter_core::Rect<GlobalLogical>,
    )> {
        let SceneObjectPayload::Text(text) = &object.payload else {
            return None;
        };
        let requested_geometry =
            text_caret_geometry(text, object.local_bounds, requested, maximum_text_bytes)
                .ok()??;
        let local_point = Point::new(
            requested_geometry.caret_rect.min.x,
            (requested_geometry.line_rect.min.y + requested_geometry.line_rect.max.y) * 0.5,
        );
        let hit =
            hit_test_text(text, object.local_bounds, local_point, maximum_text_bytes).ok()??;
        Some((
            object.transform.transform_point(local_point),
            hit.position,
            object.transform.transform_rect_bounds(hit.caret_rect),
        ))
    }

    fn later_visual_line_position(
        object: &SceneObject,
        maximum_text_bytes: usize,
    ) -> Option<TextCaretPosition> {
        let SceneObjectPayload::Text(text) = &object.payload else {
            return None;
        };
        let first = text_caret_geometry(
            text,
            object.local_bounds,
            TextCaretPosition::new(0, TextCaretAffinity::After),
            maximum_text_bytes,
        )
        .ok()??;
        text.text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .chain(std::iter::once(text.text.len()))
            .skip(1)
            .find_map(|offset| {
                let position = TextCaretPosition::new(offset, TextCaretAffinity::After);
                let geometry =
                    text_caret_geometry(text, object.local_bounds, position, maximum_text_bytes)
                        .ok()??;
                (geometry.line_rect.min.y > first.line_rect.min.y).then_some(position)
            })
    }

    #[test]
    fn background_drag_can_cross_an_output_boundary_in_global_coordinates() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller.document.set_active_tool(ToolKind::Region);

        assert_eq!(
            controller.pointer_press(Point::new(95.0, 10.0)).unwrap(),
            ControllerAction::Redraw
        );
        assert_eq!(
            controller.pointer_motion(Point::new(105.0, 30.0)).unwrap(),
            ControllerAction::MetadataRedraw
        );
        assert_eq!(
            controller.pointer_release(Point::new(105.0, 30.0)).unwrap(),
            ControllerAction::Redraw
        );
        assert_eq!(controller.document.capture_regions.len(), 1);
        assert_eq!(
            controller.document.capture_regions[0].rect,
            cookie_cutter_core::Rect::from_xywh(95.0, 10.0, 10.0, 20.0).unwrap()
        );
    }

    #[test]
    fn enter_without_a_region_keeps_the_session_and_requests_instruction() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        assert_eq!(
            controller.key_press(EditorKey::Enter).unwrap(),
            ControllerAction::Instruction
        );
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn escape_cancels_even_during_a_drag_without_committing_it() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller.pointer_press(Point::new(1.0, 2.0)).unwrap();
        controller.pointer_motion(Point::new(30.0, 40.0)).unwrap();
        assert_eq!(
            controller.key_press(EditorKey::Escape).unwrap(),
            ControllerAction::Cancel
        );
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn enter_with_a_region_finalizes_the_retained_document() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller.pointer_press(Point::new(1.0, 2.0)).unwrap();
        controller.pointer_release(Point::new(30.0, 40.0)).unwrap();
        assert_eq!(
            controller.key_press(EditorKey::Enter).unwrap(),
            ControllerAction::Finalize(EditorFinalizeAction::Copy)
        );
        assert_eq!(controller.document.capture_regions.len(), 1);
    }

    #[test]
    fn enter_commits_one_active_region_gesture_before_finalizing() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller.pointer_press(Point::new(4.0, 5.0)).unwrap();
        controller.pointer_motion(Point::new(40.0, 50.0)).unwrap();

        assert_eq!(
            controller.key_press(EditorKey::Enter).unwrap(),
            ControllerAction::Finalize(EditorFinalizeAction::Copy)
        );
        assert_eq!(controller.document.capture_regions.len(), 1);
        assert_eq!(
            controller.document.capture_regions[0].rect,
            cookie_cutter_core::Rect::from_xywh(4.0, 5.0, 36.0, 45.0).unwrap()
        );
        assert!(controller.document.undo().unwrap());
        assert!(controller.document.capture_regions.is_empty());
        assert!(!controller.document.undo().unwrap());
    }

    #[test]
    fn toolbar_press_is_owned_before_canvas_and_exposes_hover_and_pressed_state() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        let item = ToolbarItem::Tool(ToolKind::Rectangle);
        assert_eq!(
            controller
                .route_pointer_press(Point::new(10.0, 10.0), Some(item))
                .unwrap(),
            ControllerAction::ToolbarRedraw
        );
        let visual = controller.toolbar_visual_state();
        assert_eq!(visual.hovered, Some(item));
        assert_eq!(visual.pressed, Some(item));
        assert!(controller.document.capture_regions.is_empty());

        assert_eq!(
            controller
                .route_pointer_release(Point::new(10.0, 10.0), Some(item))
                .unwrap(),
            ControllerAction::ToolbarRedraw
        );
        assert_eq!(controller.document.active_tool, ToolKind::Rectangle);
        assert_eq!(controller.toolbar_visual_state().pressed, None);
        assert!(controller.document.capture_regions.is_empty());
    }

    #[test]
    fn no_op_z_order_toolbar_release_still_clears_pressed_chrome() {
        for item in [
            ToolbarItem::ZOrder(ZOrderDirection::Forward),
            ToolbarItem::ZOrder(ZOrderDirection::Backward),
        ] {
            let mut empty = controller_with_region();
            empty
                .route_pointer_press(Point::new(1.0, 1.0), Some(item))
                .unwrap();
            assert_eq!(empty.toolbar_visual_state().pressed, Some(item));
            assert_eq!(
                empty
                    .route_pointer_release(Point::new(1.0, 1.0), Some(item))
                    .unwrap(),
                ControllerAction::ToolbarRedraw
            );
            assert_eq!(empty.toolbar_visual_state().pressed, None);

            let mut boundary = controller_with_region();
            let object = boundary
                .document
                .add_object(
                    build_tool_prototype(
                        ToolKind::Rectangle,
                        &boundary.tool_defaults,
                        &boundary.document,
                        Point::new(10.0, 10.0),
                    )
                    .unwrap(),
                )
                .unwrap();
            boundary
                .document
                .selection
                .select_object(object, SelectionMode::Replace);
            let history_before = boundary.document.history_depth();
            boundary
                .route_pointer_press(Point::new(1.0, 1.0), Some(item))
                .unwrap();
            assert_eq!(
                boundary
                    .route_pointer_release(Point::new(1.0, 1.0), Some(item))
                    .unwrap(),
                ControllerAction::ToolbarRedraw
            );
            assert_eq!(boundary.toolbar_visual_state().pressed, None);
            assert_eq!(boundary.document.history_depth(), history_before);
        }
    }

    #[test]
    fn toolbar_actions_share_enter_region_validation_and_finalize_actions() {
        for (item, expected) in [
            (
                ToolbarItem::Action(EditorFinalizeAction::Copy),
                EditorFinalizeAction::Copy,
            ),
            (
                ToolbarItem::Action(EditorFinalizeAction::Save),
                EditorFinalizeAction::Save,
            ),
            (
                ToolbarItem::Action(EditorFinalizeAction::Pin),
                EditorFinalizeAction::Pin,
            ),
        ] {
            let mut empty = EditorController::new(&Config::default()).unwrap();
            empty
                .route_pointer_press(Point::new(1.0, 1.0), Some(item))
                .unwrap();
            assert_eq!(
                empty
                    .route_pointer_release(Point::new(1.0, 1.0), Some(item))
                    .unwrap(),
                ControllerAction::Instruction
            );

            let mut selected = EditorController::new(&Config::default()).unwrap();
            selected.pointer_press(Point::new(100.0, 100.0)).unwrap();
            selected.pointer_release(Point::new(200.0, 200.0)).unwrap();
            selected
                .route_pointer_press(Point::new(1.0, 1.0), Some(item))
                .unwrap();
            assert_eq!(
                selected
                    .route_pointer_release(Point::new(1.0, 1.0), Some(item))
                    .unwrap(),
                ControllerAction::Finalize(expected)
            );
        }
    }

    #[test]
    fn controller_undo_and_redo_discard_a_preview_and_redraw_committed_history() {
        let mut controller = EditorController::new(&Config::default()).unwrap();
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(30.0, 30.0)).unwrap();
        assert_eq!(controller.undo().unwrap(), ControllerAction::Redraw);
        assert!(controller.document.capture_regions.is_empty());
        assert_eq!(controller.redo().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.capture_regions.len(), 1);
    }

    #[test]
    fn every_object_tool_previews_then_commits_exactly_one_undoable_command() {
        let cases = [
            (ToolKind::Pencil, SceneObjectKind::Pencil),
            (ToolKind::Brush, SceneObjectKind::Brush),
            (ToolKind::Rectangle, SceneObjectKind::Rectangle),
            (ToolKind::Ellipse, SceneObjectKind::Ellipse),
            (ToolKind::Arrow, SceneObjectKind::Arrow),
            (ToolKind::Step, SceneObjectKind::Step),
            (ToolKind::Text, SceneObjectKind::Text),
            (ToolKind::Blur, SceneObjectKind::Blur),
            (ToolKind::SmartCensor, SceneObjectKind::SmartCensor),
            (ToolKind::Pixelate, SceneObjectKind::Pixelate),
            (ToolKind::StrongBlur, SceneObjectKind::StrongBlur),
            (ToolKind::StrongPixelate, SceneObjectKind::StrongPixelate),
            (ToolKind::Eraser, SceneObjectKind::Eraser),
        ];

        for (tool, expected_kind) in cases {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            let history_before = controller.document.history_depth();

            let press_action = controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
            assert_eq!(
                press_action,
                if tool == ToolKind::Arrow {
                    ControllerAction::None
                } else {
                    ControllerAction::Redraw
                },
                "{tool:?} did not begin"
            );
            assert!(controller.document.scene_objects.is_empty());
            let initial_preview = controller.presentation_document();
            if matches!(
                tool,
                ToolKind::Rectangle | ToolKind::Ellipse | ToolKind::SmartCensor
            ) {
                assert!(controller.active_geometry_preview().is_none());
                assert!(initial_preview.scene_objects.is_empty(), "{tool:?}");
            } else if tool == ToolKind::Arrow {
                assert!(controller.active_geometry_preview().is_none());
                assert_eq!(initial_preview.scene_objects.len(), 1);
            } else {
                assert_eq!(initial_preview.scene_objects.len(), 1, "{tool:?}");
                assert_eq!(initial_preview.scene_objects[0].kind(), expected_kind);
            }
            assert_eq!(initial_preview.history_depth(), (0, 0), "{tool:?}");
            assert!(initial_preview.selection.region_ids.is_empty(), "{tool:?}");
            assert!(initial_preview.selection.object_ids.is_empty(), "{tool:?}");

            assert_eq!(
                controller.pointer_motion(Point::new(50.0, 40.0)).unwrap(),
                ControllerAction::Redraw,
                "{tool:?} did not preview motion"
            );
            let moved_preview = controller.presentation_document();
            assert_eq!(moved_preview.scene_objects.len(), 1, "{tool:?}");
            assert_eq!(controller.document.history_depth(), history_before);

            let commit = controller.pointer_release(Point::new(50.0, 40.0)).unwrap();
            if matches!(tool, ToolKind::Pencil | ToolKind::Brush) {
                assert!(
                    matches!(commit, ControllerAction::StrokeCommitted(_)),
                    "{tool:?} did not use the incremental commit path: {commit:?}"
                );
            } else if matches!(
                tool,
                ToolKind::Rectangle
                    | ToolKind::Ellipse
                    | ToolKind::SmartCensor
                    | ToolKind::Arrow
                    | ToolKind::Step
                    | ToolKind::Blur
                    | ToolKind::Pixelate
                    | ToolKind::StrongBlur
                    | ToolKind::StrongPixelate
            ) {
                assert!(
                    matches!(commit, ControllerAction::GeometryCommitted(_)),
                    "{tool:?} did not promote its preview: {commit:?}"
                );
            } else {
                assert_eq!(commit, ControllerAction::Redraw, "{tool:?} did not commit");
            }
            assert_eq!(controller.document.scene_objects.len(), 1, "{tool:?}");
            assert_eq!(controller.document.scene_objects[0].kind(), expected_kind);
            if tool == ToolKind::Text {
                controller.insert_text("kept").unwrap();
                controller.finish_text_editing().unwrap();
            }
            assert_eq!(
                controller.document.history_depth().0,
                history_before.0 + 1,
                "{tool:?} committed more than one command"
            );
            assert!(controller.document.undo().unwrap(), "{tool:?}");
            assert!(controller.document.scene_objects.is_empty(), "{tool:?}");
            assert_eq!(controller.document.history_depth().0, history_before.0);
        }
    }

    #[test]
    fn strong_effect_prototypes_are_at_least_four_times_the_ordinary_strength() {
        let config = Config::default();
        let document = cookie_cutter_core::EditorDocument::from_config(&config).unwrap();
        let anchor = Point::new(10.0, 10.0);
        let blur =
            build_tool_prototype(ToolKind::StrongBlur, &config.tools, &document, anchor).unwrap();
        let pixelate =
            build_tool_prototype(ToolKind::StrongPixelate, &config.tools, &document, anchor)
                .unwrap();

        let SceneObjectPayload::StrongBlur { radius, .. } = blur.payload else {
            panic!("strong blur prototype had the wrong payload");
        };
        let SceneObjectPayload::StrongPixelate { block_size, .. } = pixelate.payload else {
            panic!("strong pixelate prototype had the wrong payload");
        };
        assert!((radius - config.tools.blur.radius * 4.0).abs() < f64::EPSILON);
        assert!((block_size - config.tools.pixelate.block_size * 4.0).abs() < f64::EPSILON);
    }

    #[test]
    fn arrow_click_is_invisible_and_discarded_until_a_real_drag_begins() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Arrow);
        let point = Point::new(20.0, 20.0);

        assert_eq!(
            controller.pointer_press(point).unwrap(),
            ControllerAction::None
        );
        assert!(controller.active_geometry_preview().is_none());
        assert_eq!(
            controller.pointer_release(point).unwrap(),
            ControllerAction::None
        );
        assert!(controller.document.scene_objects.is_empty());
        assert_eq!(controller.document.history_depth(), (1, 0));
    }

    #[test]
    fn step_tool_uses_capture_allocator_and_undo_restores_it() {
        let mut config = Config::default();
        config.editor.step_counter_start = 7;
        let mut controller = EditorController::new(&config).unwrap();
        controller
            .document
            .add_region(cookie_cutter_core::Rect::from_xywh(0.0, 0.0, 100.0, 100.0).unwrap())
            .unwrap();
        controller.document.set_active_tool(ToolKind::Step);

        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(10.0, 10.0)).unwrap();
        assert_eq!(controller.document.next_step_number(), 8);
        assert!(matches!(
            controller.document.scene_objects[0].payload,
            SceneObjectPayload::Step(ref step) if step.label == 7
        ));
        assert!(controller.document.undo().unwrap());
        assert_eq!(controller.document.next_step_number(), 7);
    }

    #[test]
    fn four_retargeted_steps_can_be_cropped_and_finalized_with_every_action() {
        for action in [
            EditorFinalizeAction::Copy,
            EditorFinalizeAction::Save,
            EditorFinalizeAction::Pin,
        ] {
            let screen = CoreRect::from_xywh(0.0, 0.0, 2560.0, 1440.0).unwrap();
            let mut controller =
                EditorController::new_with_capture_regions(&Config::default(), vec![screen])
                    .unwrap();
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Step))
                .unwrap();
            let centers = [
                Point::new(400.0, 400.0),
                Point::new(600.0, 400.0),
                Point::new(800.0, 400.0),
                Point::new(1000.0, 400.0),
            ];
            for center in centers {
                controller.pointer_press(center).unwrap();
                controller.pointer_release(center).unwrap();
            }
            assert_eq!(controller.document.scene_objects.len(), 4);
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Pointer))
                .unwrap();
            for center in centers {
                controller.pointer_press(center).unwrap();
                controller.pointer_release(center).unwrap();
                let handle = controller
                    .interaction
                    .step_start_handle(&controller.document)
                    .unwrap();
                assert_eq!(handle, center);
                let tip = Point::new(center.x + 100.0, 600.0);
                controller.pointer_press(handle).unwrap();
                controller.pointer_motion(tip).unwrap();
                controller.pointer_release(tip).unwrap();
            }
            controller
                .activate_toolbar(ToolbarItem::Tool(ToolKind::Region))
                .unwrap();
            controller.pointer_press(Point::new(300.0, 300.0)).unwrap();
            controller
                .pointer_motion(Point::new(1301.0, 701.0))
                .unwrap();
            controller
                .pointer_release(Point::new(1301.0, 701.0))
                .unwrap();
            assert_eq!(controller.document.capture_regions.len(), 1);
            assert_eq!(
                controller
                    .activate_toolbar(ToolbarItem::Action(action))
                    .unwrap(),
                ControllerAction::Finalize(action)
            );
            let document = controller.finalization_document().unwrap();
            assert_eq!(
                document.capture_regions[0].rect,
                CoreRect::from_xywh(300.0, 300.0, 1001.0, 401.0).unwrap()
            );
            assert_eq!(document.scene_objects.len(), 4);
            assert!(document.scene_objects.iter().all(|object| matches!(&object.payload,SceneObjectPayload::Step(step) if step.start.is_some())));
        }
    }

    #[test]
    fn step_start_drag_updates_the_displayed_scene_before_committing() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Step);
        controller.pointer_press(Point::new(20.0, 20.0)).unwrap();
        controller.pointer_release(Point::new(20.0, 20.0)).unwrap();
        let id = controller.document.scene_objects[0].id;
        let original = controller.document.object(id).unwrap().clone();
        controller.document.set_active_tool(ToolKind::Pointer);
        let id = controller.document.scene_objects[0].id;
        controller
            .document
            .selection
            .select_object(id, SelectionMode::Replace);
        let handle = controller
            .interaction
            .step_start_handle(&controller.document)
            .unwrap();
        assert_eq!(handle, Point::new(20.0, 20.0));
        controller.pointer_press(handle).unwrap();
        let tip = Point::new(90.0, 70.0);
        controller.pointer_motion(tip).unwrap();
        assert_eq!(controller.document.object(id).unwrap(), &original);
        assert_eq!(controller.displayed_regions().len(), 1);
        let displayed = controller.presentation_document();
        let object = displayed.object(id).unwrap();
        let SceneObjectPayload::Step(step) = &object.payload else {
            panic!("expected step")
        };
        assert_eq!(object.transform.transform_point(step.start.unwrap()), tip);
        assert_eq!(
            controller.active_transform_redraw_bounds().unwrap().max,
            tip
        );
        controller.pointer_release(tip).unwrap();
        assert_eq!(controller.document.object(id).unwrap(), object);
        controller.document.undo().unwrap();
        assert_eq!(
            controller.presentation_document().object(id).unwrap(),
            &original
        );
    }

    #[test]
    fn text_tool_accepts_direct_utf8_and_backspace_at_scalar_boundaries() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(60.0, 40.0)).unwrap();
        assert!(controller.is_editing_text());

        controller.insert_text("Привет").unwrap();
        controller.insert_text("!").unwrap();
        controller.backspace_text().unwrap();
        assert!(matches!(
            &controller.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == "Привет"
        ));
        assert_eq!(
            controller.finish_text_editing().unwrap(),
            ControllerAction::Redraw
        );
        assert!(!controller.is_editing_text());
    }

    #[test]
    fn text_navigation_and_backspace_use_extended_grapheme_boundaries() {
        const COMBINING: &str = "e\u{301}";
        const FAMILY: &str = "👨‍👩‍👧‍👦";
        const FLAG: &str = "🇷🇸";
        let value = format!("{COMBINING}{FAMILY}{FLAG}");
        let boundaries = value
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .chain(std::iter::once(value.len()))
            .collect::<Vec<_>>();
        assert_eq!(boundaries.len(), 4);

        let mut navigation = controller_with_region();
        navigation.document.set_active_tool(ToolKind::Text);
        navigation.pointer_press(Point::new(10.0, 10.0)).unwrap();
        navigation.pointer_release(Point::new(60.0, 40.0)).unwrap();
        navigation.insert_text(&value).unwrap();
        assert_eq!(
            navigation.text_editing.as_ref().unwrap().caret.byte_offset,
            value.len()
        );
        for expected in boundaries[..boundaries.len() - 1].iter().rev() {
            assert_eq!(
                navigation.key_press(EditorKey::ArrowLeft).unwrap(),
                ControllerAction::Redraw
            );
            assert_eq!(
                navigation.text_editing.as_ref().unwrap().caret.byte_offset,
                *expected
            );
        }
        assert_eq!(
            navigation.key_press(EditorKey::ArrowLeft).unwrap(),
            ControllerAction::None
        );
        for expected in &boundaries[1..] {
            assert_eq!(
                navigation.key_press(EditorKey::ArrowRight).unwrap(),
                ControllerAction::Redraw
            );
            assert_eq!(
                navigation.text_editing.as_ref().unwrap().caret.byte_offset,
                *expected
            );
        }

        let family_start = COMBINING.len();
        navigation.text_editing.as_mut().unwrap().caret =
            TextCaretPosition::new(family_start + '👨'.len_utf8(), TextCaretAffinity::Before);
        navigation.key_press(EditorKey::ArrowLeft).unwrap();
        assert_eq!(
            navigation.text_editing.as_ref().unwrap().caret.byte_offset,
            family_start,
            "a stale interior caret clamps to the start of its grapheme"
        );
        navigation.text_editing.as_mut().unwrap().caret =
            TextCaretPosition::new(family_start + '👨'.len_utf8(), TextCaretAffinity::Before);
        navigation.key_press(EditorKey::ArrowRight).unwrap();
        assert_eq!(
            navigation.text_editing.as_ref().unwrap().caret.byte_offset,
            family_start + FAMILY.len(),
            "a stale interior caret clamps to the end of its grapheme"
        );

        let mut deletion = controller_with_region();
        deletion.document.set_active_tool(ToolKind::Text);
        deletion.pointer_press(Point::new(10.0, 10.0)).unwrap();
        deletion.pointer_release(Point::new(60.0, 40.0)).unwrap();
        deletion.insert_text(&value).unwrap();
        deletion.backspace_text().unwrap();
        assert!(matches!(
            &deletion.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == format!("{COMBINING}{FAMILY}")
        ));
        deletion.backspace_text().unwrap();
        assert!(matches!(
            &deletion.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == COMBINING
        ));
        deletion.backspace_text().unwrap();
        assert!(matches!(
            &deletion.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text.is_empty()
        ));
    }

    #[test]
    fn controller_text_session_is_one_history_entry_and_reentry_is_separate() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        let region_history = controller.document.history_depth().0;
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(60.0, 40.0)).unwrap();
        let creation_history = controller.document.history_depth().0;
        assert_eq!(creation_history, region_history + 1);

        controller.insert_text("first").unwrap();
        controller.insert_text(" draft").unwrap();
        controller.backspace_text().unwrap();
        controller.insert_text("t").unwrap();
        assert_eq!(controller.document.history_depth().0, creation_history);
        controller.finish_text_editing().unwrap();
        assert_eq!(controller.document.history_depth().0, creation_history);
        let first_final = controller.document.scene_objects[0].clone();

        controller.document.set_active_tool(ToolKind::Pointer);
        controller
            .route_pointer_double_click(Point::new(20.0, 20.0), None)
            .unwrap();
        let unchanged_depth = controller.document.history_depth().0;
        controller.finish_text_editing().unwrap();
        assert_eq!(controller.document.history_depth().0, unchanged_depth);

        controller
            .route_pointer_double_click(Point::new(20.0, 20.0), None)
            .unwrap();
        controller.insert_text("!").unwrap();
        controller.insert_text("!").unwrap();
        assert_eq!(controller.document.history_depth().0, unchanged_depth);
        controller.finish_text_editing().unwrap();
        assert_eq!(controller.document.history_depth().0, unchanged_depth + 1);
        let second_final = controller.document.scene_objects[0].clone();
        assert_ne!(first_final, second_final);

        assert_eq!(controller.undo().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.scene_objects[0], first_final);
        assert_eq!(controller.redo().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.scene_objects[0], second_final);
    }

    #[test]
    fn shift_enter_inserts_newline_and_plain_enter_commits_then_finalizes() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(10.0, 10.0)).unwrap();
        controller.insert_text("A🙂B").unwrap();
        controller.key_press(EditorKey::ArrowLeft).unwrap();
        controller.backspace_text().unwrap();
        assert!(matches!(
            &controller.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == "AB"
        ));

        controller.set_modifiers(InteractionModifiers {
            shift: true,
            ..InteractionModifiers::default()
        });
        assert_eq!(
            controller.key_press(EditorKey::Enter).unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.is_editing_text());
        assert!(matches!(
            &controller.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == "A\nB"
        ));

        controller.set_modifiers(InteractionModifiers::default());
        assert_eq!(
            controller.key_press(EditorKey::Enter).unwrap(),
            ControllerAction::Finalize(EditorFinalizeAction::Copy)
        );
        assert!(!controller.is_editing_text());
        assert_eq!(controller.document.scene_objects.len(), 1);
    }

    #[test]
    fn text_click_grows_auto_bounds_and_drag_is_an_undistorted_fixed_width_box() {
        let mut clicked = controller_with_region();
        clicked.document.set_active_tool(ToolKind::Text);
        clicked.pointer_press(Point::new(10.0, 10.0)).unwrap();
        clicked.pointer_release(Point::new(12.0, 11.0)).unwrap();
        let initial_width = clicked.document.scene_objects[0].global_bounds().width();
        assert!(matches!(
            &clicked.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.wrap_width.is_none()
        ));
        assert_close(clicked.document.scene_objects[0].transform.xx, 1.0);
        assert_close(clicked.document.scene_objects[0].transform.yy, 1.0);
        clicked.insert_text("abcdefghijklmnopqrst").unwrap();
        assert!(clicked.document.scene_objects[0].global_bounds().width() > initial_width);

        let mut dragged = controller_with_region();
        dragged.document.set_active_tool(ToolKind::Text);
        dragged.pointer_press(Point::new(10.0, 10.0)).unwrap();
        dragged.pointer_motion(Point::new(70.0, 40.0)).unwrap();
        dragged.pointer_release(Point::new(70.0, 40.0)).unwrap();
        let initial_height = dragged.document.scene_objects[0].local_bounds.height();
        assert!(matches!(
            &dragged.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(60.0)
        ));
        assert_close(dragged.document.scene_objects[0].local_bounds.width(), 60.0);
        assert_close(
            dragged.document.scene_objects[0].global_bounds().width(),
            60.0,
        );
        assert_close(dragged.document.scene_objects[0].transform.xx, 1.0);
        assert_close(dragged.document.scene_objects[0].transform.yy, 1.0);
        dragged
            .insert_text("abcdefghijklmnopqrstabcdefghijklmnopqrst")
            .unwrap();
        assert_close(dragged.document.scene_objects[0].local_bounds.width(), 60.0);
        assert!(dragged.document.scene_objects[0].local_bounds.height() > initial_height);
    }

    #[test]
    fn auto_width_uses_shaped_advances_and_persists_resolved_faces() {
        fn entered_text(value: &str) -> SceneObject {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(ToolKind::Text);
            controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
            controller.pointer_release(Point::new(10.0, 10.0)).unwrap();
            controller.insert_text(value).unwrap();
            controller.document.scene_objects[0].clone()
        }

        let narrow = entered_text("iiiiiiii");
        let wide = entered_text("WWWWWWWW");
        let (SceneObjectPayload::Text(narrow_text), SceneObjectPayload::Text(wide_text)) =
            (&narrow.payload, &wide.payload)
        else {
            unreachable!();
        };
        // Fontless test environments deliberately retain the conservative
        // fallback; hosts with the production font database prove shaping.
        if narrow_text.resolved_faces.is_empty() || wide_text.resolved_faces.is_empty() {
            return;
        }
        assert!(wide.local_bounds.width() > narrow.local_bounds.width() * 2.0);
        assert_eq!(narrow_text.resolved_faces, wide_text.resolved_faces);
    }

    #[test]
    fn text_side_handle_reflows_height_as_one_undoable_edit() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_motion(Point::new(90.0, 40.0)).unwrap();
        controller.pointer_release(Point::new(90.0, 40.0)).unwrap();
        controller
            .insert_text("wrap these shaped words across several lines")
            .unwrap();
        controller.finish_text_editing().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);
        let id = controller.document.scene_objects[0].id;
        controller
            .document
            .selection
            .select_object(id, SelectionMode::Replace);
        let before = controller.document.object(id).unwrap().clone();
        let history_before = controller.document.history_depth().0;
        let global = before.global_bounds();
        let handle = Point::new(global.max.x, (global.min.y + global.max.y) * 0.5);
        let release = Point::new(global.min.x + 32.0, handle.y);

        controller.pointer_press(handle).unwrap();
        controller.pointer_motion(release).unwrap();
        controller.pointer_release(release).unwrap();

        let after = controller.document.object(id).unwrap();
        assert_eq!(after.transform, before.transform);
        assert_close(after.local_bounds.width(), 32.0);
        assert!(after.local_bounds.height() > before.local_bounds.height());
        assert!(matches!(
            &after.payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(32.0)
        ));
        assert_eq!(controller.document.history_depth().0, history_before + 1);
        assert_eq!(controller.undo().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.object(id).unwrap(), &before);
    }

    #[test]
    fn text_side_handle_crossing_reflows_and_mirrors_the_committed_text() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_motion(Point::new(90.0, 40.0)).unwrap();
        controller.pointer_release(Point::new(90.0, 40.0)).unwrap();
        controller.insert_text("mirrored text").unwrap();
        controller.finish_text_editing().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);
        let id = controller.document.scene_objects[0].id;
        controller
            .document
            .selection
            .select_object(id, SelectionMode::Replace);
        let before = controller.document.object(id).unwrap().clone();
        let global = before.global_bounds();
        let handle = Point::new(global.max.x, (global.min.y + global.max.y) * 0.5);
        let release = Point::new(global.min.x - 24.0, handle.y);

        controller.pointer_press(handle).unwrap();
        controller.pointer_motion(release).unwrap();
        let Some(InteractionPreview::ReflowingText(preview)) = controller.interaction.preview()
        else {
            panic!("crossing a text side handle must retain a reflow preview");
        };
        assert!(preview.transform.xx.is_sign_negative());
        controller.pointer_release(release).unwrap();

        let after = controller.document.object(id).unwrap();
        assert!(after.transform.xx.is_sign_negative());
        assert_close(after.global_bounds().min.x, release.x);
        assert_close(after.global_bounds().max.x, global.min.x);
        assert!(matches!(
            &after.payload,
            SceneObjectPayload::Text(text) if text.wrap_width == Some(24.0)
        ));
        assert_eq!(controller.undo().unwrap(), ControllerAction::Redraw);
        assert_eq!(controller.document.object(id).unwrap(), &before);
    }

    #[test]
    fn empty_text_is_discarded_and_click_outside_commits_nonempty_text() {
        let mut empty = controller_with_region();
        empty.document.set_active_tool(ToolKind::Text);
        let empty_history_before = empty.document.history_depth();
        empty.pointer_press(Point::new(10.0, 10.0)).unwrap();
        empty.pointer_release(Point::new(10.0, 10.0)).unwrap();
        assert_eq!(empty.document.scene_objects.len(), 1);
        assert_eq!(empty.document.history_depth().0, empty_history_before.0 + 1);
        empty.pointer_press(Point::new(150.0, 150.0)).unwrap();
        assert!(!empty.is_editing_text());
        assert!(empty.document.scene_objects.is_empty());
        assert_eq!(empty.document.history_depth(), empty_history_before);

        let mut retained = controller_with_region();
        retained.document.set_active_tool(ToolKind::Text);
        retained.pointer_press(Point::new(10.0, 10.0)).unwrap();
        retained.pointer_release(Point::new(10.0, 10.0)).unwrap();
        let retained_creation_history = retained.document.history_depth();
        retained.insert_text("kept").unwrap();
        retained.pointer_press(Point::new(150.0, 150.0)).unwrap();
        assert!(!retained.is_editing_text());
        assert!(matches!(
            &retained.document.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == "kept"
        ));
        assert_eq!(retained.document.history_depth(), retained_creation_history);
    }

    #[test]
    fn normal_click_in_active_text_moves_shaped_caret_without_committing_session() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(90.0, 40.0)).unwrap();
        controller.insert_text("alpha beta gamma").unwrap();

        let object = controller.document.scene_objects[0].clone();
        let Some((point, expected, _)) = shaped_click(
            &object,
            TextCaretPosition::new("alpha ".len(), TextCaretAffinity::After),
            controller.maximum_text_bytes,
        ) else {
            return;
        };
        let history_before = controller.document.history_depth();

        assert_eq!(
            controller.route_pointer_press(point, None).unwrap(),
            ControllerAction::Redraw
        );
        assert_eq!(controller.text_editing.as_ref().unwrap().caret, expected);
        assert_eq!(controller.document.history_depth(), history_before);
        controller.route_pointer_release(point, None).unwrap();
        assert!(controller.is_editing_text());
        assert_eq!(controller.document.history_depth(), history_before);
    }

    #[test]
    fn double_click_places_wrapped_ltr_caret_at_the_shaped_position() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_motion(Point::new(80.0, 40.0)).unwrap();
        controller.pointer_release(Point::new(80.0, 40.0)).unwrap();
        controller
            .insert_text("alpha beta gamma delta epsilon")
            .unwrap();
        controller.finish_text_editing().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);

        let object = controller.document.scene_objects[0].clone();
        let Some(requested) = later_visual_line_position(&object, controller.maximum_text_bytes)
        else {
            return;
        };
        let Some((point, expected, _)) =
            shaped_click(&object, requested, controller.maximum_text_bytes)
        else {
            return;
        };
        let history_before = controller.document.history_depth();

        controller.route_pointer_double_click(point, None).unwrap();
        assert_eq!(controller.text_editing.as_ref().unwrap().caret, expected);
        assert_eq!(controller.document.history_depth(), history_before);
    }

    #[test]
    fn double_click_places_wrapped_rtl_caret_at_the_shaped_position() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_motion(Point::new(80.0, 40.0)).unwrap();
        controller.pointer_release(Point::new(80.0, 40.0)).unwrap();
        controller.insert_text("אבגדה וזחטי כלמנס עפצקר").unwrap();
        controller.finish_text_editing().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);

        let object = controller.document.scene_objects[0].clone();
        let Some(requested) = later_visual_line_position(&object, controller.maximum_text_bytes)
        else {
            return;
        };
        let Some((point, expected, _)) =
            shaped_click(&object, requested, controller.maximum_text_bytes)
        else {
            return;
        };
        let history_before = controller.document.history_depth();

        controller.route_pointer_double_click(point, None).unwrap();
        assert_eq!(controller.text_editing.as_ref().unwrap().caret, expected);
        assert_eq!(controller.document.history_depth(), history_before);
    }

    #[test]
    fn double_click_reenters_existing_text_and_caret_stays_editor_only() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(10.0, 10.0)).unwrap();
        controller.insert_text("hello").unwrap();
        controller.finish_text_editing().unwrap();
        controller.document.set_active_tool(ToolKind::Pointer);

        let bounds = controller.document.scene_objects[0].global_bounds();
        let end_point = Point::new(bounds.max.x - 1.0, (bounds.min.y + bounds.max.y) * 0.5);

        assert_eq!(
            controller
                .route_pointer_double_click(end_point, None)
                .unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.is_editing_text());
        assert_eq!(
            controller.text_editing.as_ref().unwrap().caret.byte_offset,
            "hello".len()
        );
        controller.insert_text("!").unwrap();
        let snapshot = controller.into_render_snapshot();
        assert!(matches!(
            &snapshot.scene_objects[0].payload,
            SceneObjectPayload::Text(text) if text.text == "hello!"
        ));
        assert_eq!(snapshot.history_depth(), (0, 0));
    }

    #[test]
    fn presentation_snapshot_preserves_selection_for_ui_chrome() {
        let mut controller = controller_with_region();
        let region = controller.document.capture_regions[0].id;
        controller
            .document
            .selection
            .select_region(region, SelectionMode::Replace);

        let snapshot = controller.presentation_document();

        assert_eq!(snapshot.selection.region_ids, vec![region]);
        assert!(snapshot.selection.object_ids.is_empty());
        assert_eq!(snapshot.history_depth(), (0, 0));
    }

    #[test]
    fn double_clicking_the_active_pristine_placeholder_does_not_delete_its_target() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Text);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(10.0, 10.0)).unwrap();
        let object = controller.document.scene_objects[0].id;

        assert_eq!(
            controller
                .route_pointer_double_click(Point::new(20.0, 20.0), None)
                .unwrap(),
            ControllerAction::Redraw
        );
        assert!(controller.is_editing_text());
        assert!(controller.document.object(object).is_ok());
    }

    #[test]
    fn controller_z_order_action_is_one_undoable_stable_group_command() {
        let mut controller = controller_with_region();
        let ids = (0..4)
            .map(|offset| {
                controller
                    .document
                    .add_object(
                        build_tool_prototype(
                            ToolKind::Rectangle,
                            &controller.tool_defaults,
                            &controller.document,
                            Point::new(10.0 + f64::from(offset), 10.0),
                        )
                        .unwrap(),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        controller
            .document
            .selection
            .select_object(ids[0], SelectionMode::Replace);
        controller
            .document
            .selection
            .select_object(ids[2], SelectionMode::Add);
        let history_before = controller.document.history_depth().0;
        assert_eq!(
            controller
                .reorder_selected_objects(ZOrderDirection::Forward)
                .unwrap(),
            ControllerAction::Redraw
        );
        assert_eq!(
            controller
                .document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            vec![ids[1], ids[0], ids[3], ids[2]]
        );
        assert_eq!(controller.document.history_depth().0, history_before + 1);
        assert!(controller.document.undo().unwrap());
        assert_eq!(
            controller
                .document
                .scene_objects
                .iter()
                .map(|object| object.id)
                .collect::<Vec<_>>(),
            ids
        );
    }

    #[test]
    fn object_creation_outside_the_region_union_is_retained() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Rectangle);
        let history_before = controller.document.history_depth();

        assert_eq!(
            controller.pointer_press(Point::new(150.0, 150.0)).unwrap(),
            ControllerAction::Redraw
        );
        controller.pointer_motion(Point::new(190.0, 180.0)).unwrap();
        assert!(matches!(
            controller
                .pointer_release(Point::new(190.0, 180.0))
                .unwrap(),
            ControllerAction::GeometryCommitted(_)
        ));
        assert_eq!(controller.document.scene_objects.len(), 1);
        assert_eq!(
            controller.document.selection.object_ids,
            vec![controller.document.scene_objects[0].id]
        );
        assert_eq!(controller.document.history_depth().0, history_before.0 + 1);
    }

    #[test]
    fn marquee_release_always_clears_preview_and_commits_group_selection() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Rectangle);
        for (start, end) in [
            (Point::new(10.0, 10.0), Point::new(20.0, 20.0)),
            (Point::new(40.0, 10.0), Point::new(50.0, 20.0)),
        ] {
            controller.pointer_press(start).unwrap();
            controller.pointer_motion(end).unwrap();
            controller.pointer_release(end).unwrap();
        }
        let expected = controller
            .document
            .scene_objects
            .iter()
            .map(|object| object.id)
            .collect::<Vec<_>>();
        controller.document.set_active_tool(ToolKind::Pointer);

        for _ in 0..2 {
            controller.pointer_press(Point::new(-10.0, -10.0)).unwrap();
            controller.pointer_motion(Point::new(60.0, 30.0)).unwrap();
            assert!(controller.presentation_chrome().object_marquee.is_some());
            assert_eq!(
                controller.pointer_release(Point::new(60.0, 30.0)).unwrap(),
                ControllerAction::MetadataRedraw
            );
            assert!(controller.presentation_chrome().object_marquee.is_none());
            assert_eq!(controller.document.selection.object_ids, expected);
        }
    }

    #[test]
    fn freehand_tools_retain_the_sampled_pointer_path_in_one_command() {
        for tool in [ToolKind::Pencil, ToolKind::Brush, ToolKind::Eraser] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            let history_before = controller.document.history_depth().0;
            controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
            controller.pointer_motion(Point::new(20.0, 15.0)).unwrap();
            controller.pointer_motion(Point::new(17.0, 30.0)).unwrap();
            controller.pointer_release(Point::new(35.0, 25.0)).unwrap();

            let samples = match &controller.document.scene_objects[0].payload {
                SceneObjectPayload::Pencil(pencil) => &pencil.samples,
                SceneObjectPayload::Brush(brush) => &brush.samples,
                SceneObjectPayload::Eraser { samples, .. } => samples,
                payload => panic!("{tool:?} created unexpected {payload:?}"),
            };
            assert_eq!(samples.len(), 4, "{tool:?}");
            assert_eq!(
                controller.document.selection.object_ids,
                vec![controller.document.scene_objects[0].id],
                "{tool:?}"
            );
            assert_eq!(controller.document.history_depth().0, history_before + 1);
            assert!(controller.document.undo().unwrap());
            assert!(controller.document.scene_objects.is_empty());
        }
    }

    #[test]
    fn shift_pencil_and_brush_replace_motion_with_one_snapped_line() {
        for tool in [ToolKind::Pencil, ToolKind::Brush] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            controller.set_modifiers(InteractionModifiers {
                shift: true,
                ..InteractionModifiers::default()
            });
            let anchor = Point::new(10.0, 10.0);
            let pointer = Point::new(40.0, 30.0);
            controller.pointer_press(anchor).unwrap();
            controller.pointer_motion(Point::new(20.0, 12.0)).unwrap();
            controller.pointer_motion(pointer).unwrap();
            controller.pointer_release(pointer).unwrap();

            let object = &controller.document.scene_objects[0];
            let samples = freehand_samples(object);
            assert_eq!(samples.len(), 2, "{tool:?}");
            assert_eq!(
                object.transform.transform_point(samples[0].position),
                anchor
            );
            let radius = 30.0_f64.hypot(20.0) * std::f64::consts::FRAC_1_SQRT_2;
            let endpoint = object.transform.transform_point(samples[1].position);
            assert_close(endpoint.x, anchor.x + radius);
            assert_close(endpoint.y, anchor.y + radius);
        }
    }

    #[test]
    fn high_rate_straight_freehand_motion_coalesces_without_losing_the_endpoint() {
        let mut controller = controller_with_region();
        controller.document.set_active_tool(ToolKind::Pencil);
        let first = Point::new(10.0, 10.0);
        let endpoint = Point::new(1_020.0, 10.0);
        controller.pointer_press(first).unwrap();
        for index in 1..=100_000_u32 {
            controller
                .pointer_motion(Point::new(10.0 + f64::from(index) / 100.0, 10.0))
                .unwrap();
        }
        controller.pointer_release(endpoint).unwrap();

        let object = &controller.document.scene_objects[0];
        let samples = freehand_samples(object);
        assert_eq!(samples.len(), 2);
        assert_eq!(object.transform.transform_point(samples[0].position), first);
        assert_eq!(
            object
                .transform
                .transform_point(samples.last().unwrap().position),
            endpoint
        );
    }

    #[test]
    fn adversarial_freehand_streams_stay_within_count_and_byte_ceilings() {
        const MOTION_COUNT: u32 = 50_000;

        for tool in [ToolKind::Pencil, ToolKind::Brush, ToolKind::Eraser] {
            let mut controller = controller_with_region();
            controller.document.set_active_tool(tool);
            let history_before = controller.document.history_depth().0;
            let first: Point<GlobalLogical> = Point::new(10.0, 10.0);
            let endpoint: Point<GlobalLogical> = Point::new(750.25, 30.5);
            controller.pointer_press(first).unwrap();
            for index in 1..=MOTION_COUNT {
                let y = if index % 2 == 0 { 20.0 } else { 0.0 };
                controller
                    .pointer_motion(Point::new(10.0 + f64::from(index) / 100.0, y))
                    .unwrap();
            }
            controller.pointer_release(endpoint).unwrap();

            let object = &controller.document.scene_objects[0];
            let samples = freehand_samples(object);
            assert!(samples.len() <= MAX_FREEHAND_SAMPLES, "{tool:?}");
            assert!(
                samples.len().saturating_mul(size_of::<StrokeSample>())
                    <= MAX_FREEHAND_SAMPLE_BYTES,
                "{tool:?}"
            );
            assert_eq!(object.transform.transform_point(samples[0].position), first);
            assert_eq!(
                object
                    .transform
                    .transform_point(samples.last().unwrap().position),
                endpoint,
                "{tool:?}"
            );
            assert_eq!(
                controller.document.history_depth().0,
                history_before + 1,
                "{tool:?}"
            );
            assert!(controller.document.undo().unwrap(), "{tool:?}");
            assert!(controller.document.scene_objects.is_empty(), "{tool:?}");
            assert_eq!(
                controller.document.history_depth().0,
                history_before,
                "{tool:?}"
            );
        }
    }

    #[test]
    fn failed_freehand_commit_restores_selection_and_history_atomically() {
        let mut config = Config::default();
        config.limits.maximum_scene_objects = 1;
        let mut controller = EditorController::new(&config).unwrap();
        let region = controller
            .document
            .add_region(cookie_cutter_core::Rect::from_xywh(0.0, 0.0, 100.0, 100.0).unwrap())
            .unwrap();
        controller.document.set_active_tool(ToolKind::Rectangle);
        controller.pointer_press(Point::new(10.0, 10.0)).unwrap();
        controller.pointer_release(Point::new(30.0, 30.0)).unwrap();
        let selected_before = controller.document.selection.clone();
        let history_before = controller.document.history_depth();
        controller.document.set_active_tool(ToolKind::Brush);

        controller.pointer_press(Point::new(70.0, 70.0)).unwrap();
        let error = controller
            .pointer_release(Point::new(80.0, 80.0))
            .unwrap_err();
        assert!(matches!(
            error,
            super::EditorRuntimeError::Interaction(cookie_cutter_core::CoreError::ResourceLimit {
                resource: "scene_objects",
                ..
            })
        ));
        assert_eq!(controller.document.scene_objects.len(), 1);
        assert_eq!(controller.document.selection, selected_before);
        assert_eq!(controller.document.history_depth(), history_before);
        assert!(controller.document.region(region).is_ok());
    }
}
