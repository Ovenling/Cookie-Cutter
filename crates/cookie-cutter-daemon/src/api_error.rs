//! Content-safe translation from internal failures to the stable IPC taxonomy.
//!
//! Source errors may contain output names, compositor diagnostics, save paths,
//! or other user-controlled strings. This module intentionally classifies on
//! variants only and emits fixed messages. Callers that need the full source
//! error should keep it in process and apply the project's redacted logging
//! policy separately.

use std::io;

use cookie_cutter_core::CoreError;
use cookie_cutter_ipc::{ApiError, ApiErrorCode};
use cookie_cutter_render::{ImageError, PngError, RenderError};
use cookie_cutter_wayland::WlrCaptureError;
use rustix::io::Errno;

use crate::{
    capture::CapturePreparationError,
    editor::EditorRuntimeError,
    file::{AtomicSaveError, SavePathError},
    finalize::FinalizeError,
};

/// Converts an internal failure into a bounded, content-free IPC error.
///
/// Implementations must never forward the source error's [`std::fmt::Display`]
/// output. In particular, source paths, output labels, compositor-provided
/// reasons, and screenshot-derived data are not part of the returned error.
pub trait ToApiError {
    #[must_use]
    fn to_api_error(&self) -> ApiError;
}

#[derive(Debug, Clone, Copy)]
struct SafeMapping {
    code: ApiErrorCode,
    message: &'static str,
}

impl SafeMapping {
    fn into_api_error(self) -> ApiError {
        ApiError::new(self.code, self.message)
    }
}

const CAPTURE_BUSY: SafeMapping = SafeMapping {
    code: ApiErrorCode::CaptureBusy,
    message: "a screen capture is already active",
};
const CAPTURE_PROTOCOL_UNAVAILABLE: SafeMapping = SafeMapping {
    code: ApiErrorCode::ProtocolUnavailable,
    message: "the requested screen-capture protocol is unavailable",
};
const EDITOR_PROTOCOL_UNAVAILABLE: SafeMapping = SafeMapping {
    code: ApiErrorCode::ProtocolUnavailable,
    message: "a required Wayland editor capability is unavailable",
};
const CAPTURE_FAILED: SafeMapping = SafeMapping {
    code: ApiErrorCode::CaptureFailed,
    message: "the compositor did not provide a usable screen capture",
};
const NO_OUTPUTS: SafeMapping = SafeMapping {
    code: ApiErrorCode::CaptureFailed,
    message: "no active display output is available for capture",
};
const CAPTURE_TIMEOUT: SafeMapping = SafeMapping {
    code: ApiErrorCode::CaptureTimeout,
    message: "screen capture timed out",
};
const OPERATION_CANCELLED: SafeMapping = SafeMapping {
    code: ApiErrorCode::RequestTimeout,
    message: "the operation was cancelled before completion",
};
const OUTPUT_TOPOLOGY_CHANGED: SafeMapping = SafeMapping {
    code: ApiErrorCode::OutputTopologyChanged,
    message: "the display layout changed during the operation",
};
const OVERLAY_FAILED: SafeMapping = SafeMapping {
    code: ApiErrorCode::OverlayFailed,
    message: "the editor overlay could not be presented safely",
};
const WAYLAND_DISCONNECTED: SafeMapping = SafeMapping {
    code: ApiErrorCode::WaylandDisconnected,
    message: "the Wayland connection was lost",
};
const INVALID_CONFIG: SafeMapping = SafeMapping {
    code: ApiErrorCode::InvalidConfig,
    message: "the Cookie Cutter configuration is invalid",
};
const INVALID_FINALIZATION_REQUEST: SafeMapping = SafeMapping {
    code: ApiErrorCode::InvalidRequest,
    message: "select at least one capture region before finalizing",
};
const INVALID_SAVE_PATH: SafeMapping = SafeMapping {
    code: ApiErrorCode::InvalidRequest,
    message: "the selected save path is invalid",
};
const RESOURCE_LIMIT: SafeMapping = SafeMapping {
    code: ApiErrorCode::ResourceLimit,
    message: "the operation exceeds a configured resource limit",
};
const RENDER_FAILED: SafeMapping = SafeMapping {
    code: ApiErrorCode::RenderFailed,
    message: "the screenshot could not be rendered safely",
};
const INTERNAL_INVARIANT: SafeMapping = SafeMapping {
    code: ApiErrorCode::InternalInvariant,
    message: "Cookie Cutter encountered an internal consistency error",
};
const SAVE_PERMISSION_DENIED: SafeMapping = SafeMapping {
    code: ApiErrorCode::SavePermissionDenied,
    message: "the save destination is not writable",
};
const SAVE_PATH_PERMISSION_DENIED: SafeMapping = SafeMapping {
    code: ApiErrorCode::SavePermissionDenied,
    message: "the save path configuration is not accessible",
};
const SAVE_NO_SPACE: SafeMapping = SafeMapping {
    code: ApiErrorCode::SaveNoSpace,
    message: "the save destination has no available space",
};
const SAVE_PATH_DISCOVERY_FAILED: SafeMapping = SafeMapping {
    code: ApiErrorCode::InvalidConfig,
    message: "the configured save destination could not be resolved safely",
};

impl ToApiError for WlrCaptureError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::BackendNotImplemented { .. } | Self::BackendUnavailable { .. } => {
                CAPTURE_PROTOCOL_UNAVAILABLE
            }
            Self::AlreadyActive => CAPTURE_BUSY,
            Self::NoOutputs => NO_OUTPUTS,
            Self::InvalidOptions { .. } => INVALID_CONFIG,
            Self::TooManyOutputs { .. }
            | Self::TransactionTooLarge { .. }
            | Self::ImageMemoryBudgetExceeded { .. }
            | Self::TransactionTooManyPixels { .. } => RESOURCE_LIMIT,
            Self::InvalidFrame { .. }
            | Self::FrameFailed { .. }
            | Self::ExtSessionStopped { .. }
            | Self::ExtFrameFailed { .. }
            | Self::ExtConstraintsChanged { .. } => CAPTURE_FAILED,
            Self::TopologyChanged { .. } => OUTPUT_TOPOLOGY_CHANGED,
            Self::Timeout { .. } | Self::Cancelled => CAPTURE_TIMEOUT,
            Self::Io { operation, .. } if is_local_capture_io(operation) => CAPTURE_FAILED,
            Self::Io { .. } | Self::Dispatch { .. } => WAYLAND_DISCONNECTED,
        };
        mapping.into_api_error()
    }
}

impl ToApiError for CapturePreparationError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::Cancelled => CAPTURE_TIMEOUT,
            Self::ConversionWorker(_)
            | Self::ConversionWorkerPanicked
            | Self::SharedFrame(_)
            | Self::MismatchedImageMemoryBudget
            | Self::MissingLogicalPosition { .. }
            | Self::MissingLogicalSize { .. }
            | Self::InvalidLogicalSize { .. }
            | Self::UnknownTransform { .. }
            | Self::ImportIo { .. }
            | Self::ImportDecode { .. }
            | Self::UnsupportedImportPixelLayout
            | Self::X11
            | Self::PortalGeometry
            | Self::InconsistentScale { .. }
            | Self::InvalidScale { .. }
            | Self::FrameLength { .. } => CAPTURE_FAILED,
            Self::NoImportOutput => OUTPUT_TOPOLOGY_CHANGED,
            Self::FrameLayoutOverflow { .. } => RESOURCE_LIMIT,
            Self::Image(error) => image_mapping(error, CAPTURE_FAILED),
            Self::Render(error) => render_mapping(error, CAPTURE_FAILED),
            Self::Core(error) => core_mapping(error, CAPTURE_FAILED),
        };
        mapping.into_api_error()
    }
}

impl ToApiError for EditorRuntimeError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::Config(error) => core_mapping(error, INVALID_CONFIG),
            Self::Connect(_) | Self::Registry(_) | Self::Wayland { .. } => WAYLAND_DISCONNECTED,
            Self::MissingGlobal { .. } | Self::MissingInputSeat | Self::InputBinding { .. } => {
                EDITOR_PROTOCOL_UNAVAILABLE
            }
            Self::OutputSetMismatch { .. } | Self::TopologyChanged { .. } => {
                OUTPUT_TOPOLOGY_CHANGED
            }
            Self::SurfaceClosed { .. }
            | Self::ConfigureSizeMismatch { .. }
            | Self::MappingTimeout { .. }
            | Self::Presentation { .. } => OVERLAY_FAILED,
            Self::Interaction(error) => core_mapping(error, INTERNAL_INVARIANT),
            Self::Finalization { .. }
            | Self::UnexpectedFinalizationAck { .. }
            | Self::MismatchedFinalizationAck { .. }
            | Self::ControllerDisconnected
            | Self::ThreadPanicked => INTERNAL_INVARIANT,
        };
        mapping.into_api_error()
    }
}

impl ToApiError for FinalizeError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::Core(error) => finalize_core_mapping(error),
            Self::Render(error) => render_mapping(error, RENDER_FAILED),
            Self::Preview(_) => RENDER_FAILED,
            Self::Png(error) => match error {
                PngError::Cancelled => OPERATION_CANCELLED,
                _ => RENDER_FAILED,
            },
        };
        mapping.into_api_error()
    }
}

impl ToApiError for PngError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::Core(error) => core_mapping(error, RENDER_FAILED),
            Self::AddressSpace { .. } => RESOURCE_LIMIT,
            Self::Cancelled => OPERATION_CANCELLED,
            Self::FormatInvariant(_) => RENDER_FAILED,
        };
        mapping.into_api_error()
    }
}

impl ToApiError for SavePathError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::MissingHome
            | Self::RelativeHome(_)
            | Self::RelativeConfigHome(_)
            | Self::UserDirsTooLarge { .. }
            | Self::InvalidUserDir { .. }
            | Self::InvalidConfiguredDirectory
            | Self::InvalidRenderedFilename
            | Self::InvalidFileMode => INVALID_CONFIG,
            Self::InvalidSelectedPath => INVALID_SAVE_PATH,
            Self::Inspect { source, .. } | Self::Read { source, .. } => save_io_mapping(
                source,
                SAVE_PATH_DISCOVERY_FAILED,
                SAVE_PATH_PERMISSION_DENIED,
            ),
            Self::Clock(_) => INTERNAL_INVARIANT,
        };
        mapping.into_api_error()
    }
}

impl ToApiError for AtomicSaveError {
    fn to_api_error(&self) -> ApiError {
        let mapping = match self {
            Self::Cancelled => INTERNAL_INVARIANT,
            Self::InvalidMode(_) | Self::InvalidFilename | Self::UnsafeDirectory(_) => {
                INVALID_CONFIG
            }
            Self::CreateDirectory { source, .. }
            | Self::OpenDirectory { source, .. }
            | Self::CreateTemporary { source, .. }
            | Self::Write(source)
            | Self::Sync(source)
            | Self::Publish(source)
            | Self::SetPermissions(source)
            | Self::RemoveTemporary(source)
            | Self::SyncDirectory(source) => {
                save_io_mapping(source, SAVE_PERMISSION_DENIED, SAVE_PERMISSION_DENIED)
            }
            Self::CollisionLimit => RESOURCE_LIMIT,
        };
        mapping.into_api_error()
    }
}

fn is_local_capture_io(operation: &str) -> bool {
    matches!(
        operation,
        "memfd creation"
            | "memfd sizing"
            | "memfd size sealing"
            | "captured memfd read"
            | "ext captured memfd read"
    )
}

fn core_mapping(error: &CoreError, fallback: SafeMapping) -> SafeMapping {
    match error {
        CoreError::InvalidConfig { .. } | CoreError::UnsupportedSchema { .. } => INVALID_CONFIG,
        CoreError::ResourceLimit { .. } => RESOURCE_LIMIT,
        CoreError::InvalidGeometry(_)
        | CoreError::NonFiniteValue(_)
        | CoreError::SingularTransform
        | CoreError::NoCaptureRegion
        | CoreError::NoOutput
        | CoreError::DuplicateId
        | CoreError::MissingRegion(_)
        | CoreError::MissingObject(_)
        | CoreError::WrongObjectKind
        | CoreError::StepOverflow
        | CoreError::InvalidCommand(_) => fallback,
    }
}

fn finalize_core_mapping(error: &CoreError) -> SafeMapping {
    match error {
        CoreError::NoCaptureRegion => INVALID_FINALIZATION_REQUEST,
        CoreError::NoOutput => NO_OUTPUTS,
        _ => core_mapping(error, RENDER_FAILED),
    }
}

fn image_mapping(error: &ImageError, fallback: SafeMapping) -> SafeMapping {
    match error {
        ImageError::Overflow => RESOURCE_LIMIT,
        ImageError::Empty | ImageError::Length { .. } => fallback,
    }
}

fn render_mapping(error: &RenderError, fallback: SafeMapping) -> SafeMapping {
    match error {
        RenderError::Cancelled => OPERATION_CANCELLED,
        RenderError::Image(error) => image_mapping(error, fallback),
        RenderError::Core(error) => core_mapping(error, fallback),
        RenderError::CaptureDimensions { .. }
        | RenderError::PlanMaskDimensions { .. }
        | RenderError::InvalidPlan(_)
        | RenderError::EffectFootprint => fallback,
    }
}

fn save_io_mapping(
    error: &io::Error,
    fallback: SafeMapping,
    permission_denied: SafeMapping,
) -> SafeMapping {
    let raw = error.raw_os_error();
    if raw == Some(Errno::NOSPC.raw_os_error()) || raw == Some(Errno::DQUOT.raw_os_error()) {
        SAVE_NO_SPACE
    } else if error.kind() == io::ErrorKind::PermissionDenied
        || raw == Some(Errno::ROFS.raw_os_error())
    {
        permission_denied
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        time::{Duration, UNIX_EPOCH},
    };

    use cookie_cutter_core::CoreError;
    use cookie_cutter_render::{ImageError, PngError, RenderError};
    use cookie_cutter_wayland::{CaptureBackend, ExtCaptureFailureReason};

    use super::*;

    fn assert_code(error: &impl ToApiError, expected: ApiErrorCode) {
        let mapped = error.to_api_error();
        assert_eq!(mapped.code, expected);
        assert_eq!(mapped.retryable, expected.is_retryable());
        assert!(mapped.details.is_empty());
        assert!(!mapped.message.is_empty());
        assert!(mapped.message.len() <= ApiError::MAX_MESSAGE_LEN);
    }

    #[test]
    fn wlr_capture_variants_have_stable_recovery_codes() {
        let cases: Vec<(WlrCaptureError, ApiErrorCode)> = vec![
            (
                WlrCaptureError::BackendNotImplemented {
                    backend: CaptureBackend::ExtImageCopy,
                },
                ApiErrorCode::ProtocolUnavailable,
            ),
            (
                WlrCaptureError::BackendUnavailable {
                    interface: "protocol",
                },
                ApiErrorCode::ProtocolUnavailable,
            ),
            (WlrCaptureError::AlreadyActive, ApiErrorCode::CaptureBusy),
            (WlrCaptureError::NoOutputs, ApiErrorCode::CaptureFailed),
            (
                WlrCaptureError::InvalidOptions {
                    reason: "invalid".to_owned(),
                },
                ApiErrorCode::InvalidConfig,
            ),
            (
                WlrCaptureError::TooManyOutputs { count: 3, limit: 2 },
                ApiErrorCode::ResourceLimit,
            ),
            (
                WlrCaptureError::InvalidFrame {
                    output_registry_name: Some(7),
                    reason: "invalid".to_owned(),
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::FrameFailed {
                    output_registry_name: 7,
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::ExtSessionStopped {
                    output_registry_name: 7,
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::ExtFrameFailed {
                    output_registry_name: 7,
                    reason: ExtCaptureFailureReason::BufferConstraints,
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::ExtConstraintsChanged {
                    output_registry_name: 7,
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::TransactionTooLarge { limit: 1 },
                ApiErrorCode::ResourceLimit,
            ),
            (
                WlrCaptureError::TransactionTooManyPixels { limit: 1 },
                ApiErrorCode::ResourceLimit,
            ),
            (
                WlrCaptureError::TopologyChanged {
                    started_generation: 1,
                    current_generation: 2,
                },
                ApiErrorCode::OutputTopologyChanged,
            ),
            (
                WlrCaptureError::Timeout { timeout_ms: 1 },
                ApiErrorCode::CaptureTimeout,
            ),
            (WlrCaptureError::Cancelled, ApiErrorCode::CaptureTimeout),
            (
                WlrCaptureError::Io {
                    operation: "memfd creation",
                    message: "failure".to_owned(),
                },
                ApiErrorCode::CaptureFailed,
            ),
            (
                WlrCaptureError::Io {
                    operation: "Wayland socket read",
                    message: "failure".to_owned(),
                },
                ApiErrorCode::WaylandDisconnected,
            ),
            (
                WlrCaptureError::Dispatch {
                    message: "failure".to_owned(),
                },
                ApiErrorCode::WaylandDisconnected,
            ),
        ];

        for (error, code) in cases {
            assert_code(&error, code);
        }
    }

    #[test]
    fn capture_preparation_distinguishes_bad_frames_from_limits() {
        assert_code(
            &CapturePreparationError::Cancelled,
            ApiErrorCode::CaptureTimeout,
        );
        assert_code(
            &CapturePreparationError::MismatchedImageMemoryBudget,
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::MissingLogicalPosition {
                output: "output".to_owned(),
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::MissingLogicalSize {
                output: "output".to_owned(),
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::InvalidLogicalSize {
                output: "output".to_owned(),
                width: 0,
                height: 1,
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::UnknownTransform {
                output: "output".to_owned(),
                raw: 99,
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::InconsistentScale {
                output: "output".to_owned(),
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::InvalidScale {
                output: "output".to_owned(),
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::FrameLayoutOverflow {
                output: "output".to_owned(),
            },
            ApiErrorCode::ResourceLimit,
        );
        assert_code(
            &CapturePreparationError::FrameLength {
                output: "output".to_owned(),
                minimum: 4,
                actual: 3,
            },
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::Image(ImageError::Overflow),
            ApiErrorCode::ResourceLimit,
        );
        assert_code(
            &CapturePreparationError::Image(ImageError::Empty),
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::Render(RenderError::CaptureDimensions {
                output: "output".to_owned(),
                expected_width: 1,
                expected_height: 1,
                actual_width: 2,
                actual_height: 2,
            }),
            ApiErrorCode::CaptureFailed,
        );
        assert_code(
            &CapturePreparationError::Core(CoreError::ResourceLimit {
                resource: "pixels",
                required: 2,
                limit: 1,
            }),
            ApiErrorCode::ResourceLimit,
        );
    }

    #[test]
    fn editor_variants_separate_protocol_topology_overlay_and_invariants() {
        let cases = [
            (
                EditorRuntimeError::Config(CoreError::UnsupportedSchema {
                    found: 2,
                    expected: 1,
                }),
                ApiErrorCode::InvalidConfig,
            ),
            (
                EditorRuntimeError::Connect("failure".to_owned()),
                ApiErrorCode::WaylandDisconnected,
            ),
            (
                EditorRuntimeError::Registry("failure".to_owned()),
                ApiErrorCode::WaylandDisconnected,
            ),
            (
                EditorRuntimeError::MissingGlobal {
                    protocol: "layer-shell",
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::ProtocolUnavailable,
            ),
            (
                EditorRuntimeError::OutputSetMismatch {
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::OutputTopologyChanged,
            ),
            (
                EditorRuntimeError::MissingInputSeat,
                ApiErrorCode::ProtocolUnavailable,
            ),
            (
                EditorRuntimeError::InputBinding {
                    capability: "keyboard",
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::ProtocolUnavailable,
            ),
            (
                EditorRuntimeError::TopologyChanged {
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::OutputTopologyChanged,
            ),
            (
                EditorRuntimeError::SurfaceClosed {
                    output: "output".to_owned(),
                },
                ApiErrorCode::OverlayFailed,
            ),
            (
                EditorRuntimeError::ConfigureSizeMismatch {
                    output: "output".to_owned(),
                    expected_width: 1,
                    expected_height: 1,
                    actual_width: 2,
                    actual_height: 2,
                },
                ApiErrorCode::OverlayFailed,
            ),
            (
                EditorRuntimeError::MappingTimeout { timeout_ms: 1 },
                ApiErrorCode::OverlayFailed,
            ),
            (
                EditorRuntimeError::Presentation {
                    output: "output".to_owned(),
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::OverlayFailed,
            ),
            (
                EditorRuntimeError::Wayland {
                    operation: "dispatch",
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::WaylandDisconnected,
            ),
            (
                EditorRuntimeError::Interaction(CoreError::InvalidCommand("bad")),
                ApiErrorCode::InternalInvariant,
            ),
            (
                EditorRuntimeError::Finalization {
                    stage: "request allocation",
                    reason: "failure".to_owned(),
                },
                ApiErrorCode::InternalInvariant,
            ),
            (
                EditorRuntimeError::UnexpectedFinalizationAck { request_id: 1 },
                ApiErrorCode::InternalInvariant,
            ),
            (
                EditorRuntimeError::MismatchedFinalizationAck {
                    request_id: 1,
                    expected_request_id: 2,
                },
                ApiErrorCode::InternalInvariant,
            ),
            (
                EditorRuntimeError::ControllerDisconnected,
                ApiErrorCode::InternalInvariant,
            ),
            (
                EditorRuntimeError::ThreadPanicked,
                ApiErrorCode::InternalInvariant,
            ),
        ];

        for (error, code) in cases {
            assert_code(&error, code);
        }
    }

    #[test]
    fn finalization_uses_invalid_request_resource_and_render_buckets() {
        assert_code(
            &FinalizeError::Core(CoreError::NoCaptureRegion),
            ApiErrorCode::InvalidRequest,
        );
        assert_code(
            &FinalizeError::Core(CoreError::ResourceLimit {
                resource: "pixels",
                required: 2,
                limit: 1,
            }),
            ApiErrorCode::ResourceLimit,
        );
        assert_code(
            &FinalizeError::Render(RenderError::Image(ImageError::Overflow)),
            ApiErrorCode::ResourceLimit,
        );
        assert_code(
            &FinalizeError::Render(RenderError::InvalidPlan("invalid")),
            ApiErrorCode::RenderFailed,
        );
        assert_code(
            &FinalizeError::Render(RenderError::Cancelled),
            ApiErrorCode::RequestTimeout,
        );
        assert_code(
            &FinalizeError::Png(PngError::Cancelled),
            ApiErrorCode::RequestTimeout,
        );
        assert_code(
            &FinalizeError::Png(PngError::FormatInvariant("failure")),
            ApiErrorCode::RenderFailed,
        );
    }

    #[test]
    fn direct_png_encoding_failures_use_safe_resource_and_render_buckets() {
        assert_code(
            &PngError::AddressSpace {
                encoded_bytes: u64::MAX,
            },
            ApiErrorCode::ResourceLimit,
        );
        assert_code(
            &PngError::FormatInvariant("private internal detail"),
            ApiErrorCode::RenderFailed,
        );
        assert_code(&PngError::Cancelled, ApiErrorCode::RequestTimeout);
    }

    #[test]
    fn save_path_variants_have_safe_codes() {
        let clock = UNIX_EPOCH
            .checked_sub(Duration::from_secs(1))
            .expect("a time before the epoch is representable")
            .duration_since(UNIX_EPOCH)
            .expect_err("the constructed time predates the epoch");
        let cases = [
            (SavePathError::MissingHome, ApiErrorCode::InvalidConfig),
            (
                SavePathError::RelativeHome(PathBuf::from("relative")),
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::RelativeConfigHome(PathBuf::from("relative")),
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::Inspect {
                    path: PathBuf::from("/private/path"),
                    source: io::Error::from(io::ErrorKind::PermissionDenied),
                },
                ApiErrorCode::SavePermissionDenied,
            ),
            (
                SavePathError::Read {
                    path: PathBuf::from("/private/path"),
                    source: io::Error::other("failure"),
                },
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::UserDirsTooLarge {
                    path: PathBuf::from("/private/path"),
                    size: 1,
                },
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::InvalidUserDir {
                    line: 1,
                    reason: "invalid",
                },
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::InvalidConfiguredDirectory,
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::InvalidRenderedFilename,
                ApiErrorCode::InvalidConfig,
            ),
            (
                SavePathError::InvalidSelectedPath,
                ApiErrorCode::InvalidRequest,
            ),
            (SavePathError::InvalidFileMode, ApiErrorCode::InvalidConfig),
            (SavePathError::Clock(clock), ApiErrorCode::InternalInvariant),
        ];

        for (error, code) in cases {
            assert_code(&error, code);
        }
    }

    #[test]
    fn atomic_save_classifies_permissions_space_and_other_io() {
        let no_space = io::Error::from_raw_os_error(Errno::NOSPC.raw_os_error());
        let quota = io::Error::from_raw_os_error(Errno::DQUOT.raw_os_error());
        let read_only = io::Error::from_raw_os_error(Errno::ROFS.raw_os_error());

        assert_code(&AtomicSaveError::Cancelled, ApiErrorCode::InternalInvariant);
        assert_code(
            &AtomicSaveError::CreateDirectory {
                path: PathBuf::from("/private/path"),
                source: io::Error::from(io::ErrorKind::PermissionDenied),
            },
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::OpenDirectory {
                path: PathBuf::from("/private/path"),
                source: read_only,
            },
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::CreateTemporary {
                path: PathBuf::from("/private/path"),
                source: no_space,
            },
            ApiErrorCode::SaveNoSpace,
        );
        assert_code(&AtomicSaveError::Write(quota), ApiErrorCode::SaveNoSpace);
        assert_code(
            &AtomicSaveError::Sync(io::Error::other("failure")),
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::Publish(io::Error::other("failure")),
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::SetPermissions(io::Error::other("failure")),
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::RemoveTemporary(io::Error::other("failure")),
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::SyncDirectory(io::Error::other("failure")),
            ApiErrorCode::SavePermissionDenied,
        );
        assert_code(
            &AtomicSaveError::InvalidMode(0o777),
            ApiErrorCode::InvalidConfig,
        );
        assert_code(
            &AtomicSaveError::InvalidFilename,
            ApiErrorCode::InvalidConfig,
        );
        assert_code(
            &AtomicSaveError::UnsafeDirectory(PathBuf::from("/private/path")),
            ApiErrorCode::InvalidConfig,
        );
        assert_code(
            &AtomicSaveError::CollisionLimit,
            ApiErrorCode::ResourceLimit,
        );
    }

    #[test]
    fn mapped_messages_never_echo_dynamic_source_data() {
        const SECRET: &str = "TOP_SECRET_PATH_OUTPUT_REASON_OR_PIXEL_TEXT";
        let errors: Vec<Box<dyn ToApiError>> = vec![
            Box::new(WlrCaptureError::InvalidOptions {
                reason: SECRET.to_owned(),
            }),
            Box::new(CapturePreparationError::MissingLogicalPosition {
                output: SECRET.to_owned(),
            }),
            Box::new(EditorRuntimeError::Presentation {
                output: SECRET.to_owned(),
                reason: SECRET.to_owned(),
            }),
            Box::new(FinalizeError::Core(CoreError::InvalidConfig {
                field: "save.directory",
                message: SECRET.to_owned(),
            })),
            Box::new(SavePathError::Inspect {
                path: PathBuf::from(format!("/private/{SECRET}/screenshot.png")),
                source: io::Error::other(SECRET),
            }),
            Box::new(AtomicSaveError::CreateTemporary {
                path: PathBuf::from(format!("/private/{SECRET}/screenshot.png")),
                source: io::Error::other(SECRET),
            }),
        ];

        for source in errors {
            let mapped = source.to_api_error();
            assert!(!mapped.message.contains(SECRET));
            assert!(!mapped.message.contains("/private/"));
            assert!(mapped.details.is_empty());
        }
    }
}
