//! Composition helpers for the `Cookie Cutter` daemon.
//!
//! The executable owns the control loop. This library keeps the state machine,
//! configuration layering, atomic file publication, and service notification
//! independently testable.

pub mod api_error;
pub mod capture;
pub mod config;
pub mod editor;
pub mod file;
pub mod finalize;
pub use ovenling_crossplatform::lifecycle;
mod owner_wake;
pub mod pantry;
pub mod portal;
pub mod rolling_pin;
pub mod runtime;
pub mod server;
pub mod service;
pub mod state;
pub mod status;
pub mod window_targets;

pub use api_error::ToApiError;
pub use capture::{
    CapturePreparationError, CapturePresentation, ImportedImageSession, PreparedCapture,
    capture_options, prepare_capture, prepare_capture_budgeted,
    prepare_capture_budgeted_cancellable, prepare_imported_image_budgeted_cancellable,
    select_capture_backend,
};
pub use config::{ConfigLoadError, ConfigLoader, LoadedConfig};
pub use editor::{
    EditorCancelReason, EditorCommandError, EditorEvent, EditorFinalizeAction, EditorHandle,
    EditorOutcome, EditorPreload, EditorRuntimeError, EditorStartError,
    FinalizationRollbackOutcome, spawn_editor, spawn_editor_budgeted,
    spawn_editor_budgeted_with_notifier, spawn_editor_preloaded,
};
pub use file::{
    AtomicSaveError, AtomicSaver, PreparedSave, SaveCommitWarning, SaveCommitWarningKind,
    SavePathError, SaveReceipt, SaveTarget, SaveTimestamp, XdgSaveRoots,
};
pub use finalize::{FinalizeError, FinalizedExport, finalize_export, finalize_export_budgeted};
pub use lifecycle::{
    LifecycleEvent, LifecycleMonitor, LifecycleMonitorAcknowledgeError, LifecycleMonitorConfig,
    LifecycleMonitorFailure, LifecycleMonitorShutdownError, LifecycleMonitorStartError,
};
pub use runtime::{DaemonEndpoint, EndpointError};
pub use server::{ControlServer, DispatchRequest, ServerError, ShutdownReport};
pub use state::{SessionMachine, StateError};
pub use status::WaylandStatus;
