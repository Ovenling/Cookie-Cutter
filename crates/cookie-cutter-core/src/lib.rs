//! Pure domain model for `Cookie Cutter`.
//!
//! This crate deliberately contains no Wayland, GPU, IPC, or filesystem code.
//! It owns validated configuration, typed coordinate spaces, output snapshots,
//! export planning, retained scene data, and semantic edit history.

#![allow(
    clippy::missing_errors_doc,
    reason = "all public fallible APIs return the documented stable CoreError taxonomy"
)]

pub mod config;
pub mod error;
pub mod export;
pub mod geometry;
pub mod interaction;
pub use ovenling_crossplatform::{memory, notification};
pub mod output;
pub mod scene;
pub mod selection_geometry;
pub mod shortcuts;
pub mod step;

pub use config::{Config, TextAlignment, TextWeight};
pub use error::{CoreError, ErrorCode};
pub use export::{
    ExportPlan, ExportPlanMemoryEstimate, ExportPlanPreflight, ExportPlanner, PixelMask,
    STORED_PNG_IDAT_PAYLOAD_BYTES, capture_region_group_indices, capture_region_groups,
    stored_png_encoded_bytes, stored_png_zlib_bytes,
};
pub use geometry::{
    Affine, CapturePixels, ExportPixels, GlobalLogical, IntRect, Local, OutputLogical, Point, Rect,
    Size, SurfaceLocal,
};
pub use interaction::{
    EditorKey, HitTarget, InteractionConfig, InteractionEngine, InteractionModifiers,
    InteractionPhase, InteractionPreview, InteractionResult, ResizeHandle, SelectionKind,
    object_selection_handle_hit, snap_line_endpoint_45,
};
pub use memory::{
    ImageMemoryBudget, ImageMemoryReservation, MemoryError, PROTECTED_MAPPING_GRANULARITY_BYTES,
    protected_mapping_allocation_bytes,
};
pub use notification::EventNotifier;
pub use output::{ColorDescription, OutputGeometry, OutputSnapshot, OutputTransform};
pub use scene::{
    CaptureRegion, EditCommand, EditorDocument, ObjectId, ObjectTransform, RegionId,
    RegionTransform, SceneObject, SceneObjectKind, SelectionMode, TextEditOutcome, TextEditSession,
    ToolKind, ZOrderDirection, fallback_text_bounds,
};

pub mod shapes;
