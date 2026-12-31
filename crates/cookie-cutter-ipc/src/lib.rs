//! Versioned, bounded, same-user IPC for `Cookie Cutter`.
//!
//! The protocol deliberately carries control messages only. Screenshot pixels
//! and other bulk data never cross this boundary.

mod auth;
mod client;
mod framing;
mod protocol;
mod runtime;

pub use auth::{
    AuthError, PeerCredentials, authenticate_same_uid, authenticate_uid, peer_credentials,
};
pub use client::{BlockingClient, ClientError, DEFAULT_CONTROL_TIMEOUT, send_request};
pub use framing::{FrameError, IoStage, MAX_PAYLOAD_LEN, read_frame, write_frame};
pub use protocol::{
    ApiError, ApiErrorCode, BackendHealth, BackendStatus, Capability, CapabilityName,
    CaptureBackend, CaptureBeginParams, CaptureBeginResult, CaptureCancelParams,
    CaptureCancelResult, CaptureTerminalEvent, ConfigReloadParams, ConfigReloadResult,
    DaemonPingParams, DaemonPingResult, DaemonState, DaemonStatusParams, DaemonStatusResult,
    ImageMemoryStatus, ImageOpenParams, NotificationActionOverrides, NotificationOverrides,
    PROTOCOL_VERSION, ProtocolRange, ProtocolValidationError, Request, RequestBody, RequestMethod,
    Response, ResponseResult, RuntimeServiceStatus,
};
pub use runtime::{
    APP_RUNTIME_DIR, CONTROL_SOCKET_NAME, LOCK_FILE_NAME, RuntimePathError, RuntimePaths,
};
