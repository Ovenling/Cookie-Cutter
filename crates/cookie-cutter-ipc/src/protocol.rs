use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// The only wire protocol version implemented by this crate.
pub const PROTOCOL_VERSION: u16 = 2;
/// Both endpoints report the one supported version in the v2 status format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolRange {
    pub min: u16,
    pub max: u16,
}

impl Default for ProtocolRange {
    fn default() -> Self {
        Self {
            min: PROTOCOL_VERSION,
            max: PROTOCOL_VERSION,
        }
    }
}

/// A stable request method name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestMethod {
    DaemonPing,
    DaemonStatus,
    CaptureBegin,
    ImageOpen,
    CaptureCancel,
    ConfigReload,
}

impl RequestMethod {
    /// Returns the wire spelling for this method.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DaemonPing => "daemon.ping",
            Self::DaemonStatus => "daemon.status",
            Self::CaptureBegin => "capture.begin",
            Self::ImageOpen => "image.open",
            Self::CaptureCancel => "capture.cancel",
            Self::ConfigReload => "config.reload",
        }
    }
}

/// Parameters for `daemon.ping`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonPingParams {}

/// Parameters for `daemon.status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusParams {}

/// Parameters for `capture.begin`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureBeginParams {
    /// Wait for the capture's terminal action instead of returning at Editing.
    pub wait: bool,
    /// Notification values applied only to this editing session.
    #[serde(default, skip_serializing_if = "NotificationOverrides::is_empty")]
    pub notifications: NotificationOverrides,
}

/// Optional one-off desktop notification values for a capture or import.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "NotificationActionOverrides::is_empty")]
    pub copy: NotificationActionOverrides,
    #[serde(default, skip_serializing_if = "NotificationActionOverrides::is_empty")]
    pub save: NotificationActionOverrides,
}

impl NotificationOverrides {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.timeout_ms.is_none()
            && self.copy.is_empty()
            && self.save.is_empty()
    }
}

/// Optional values for one Copy or Save notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationActionOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

impl NotificationActionOverrides {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.title.is_none()
            && self.body.is_none()
            && self.timeout_ms.is_none()
    }
}

/// Parameters for `image.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageOpenParams {
    /// Absolute path to an existing image or a private staged copy of stdin.
    ///
    /// The daemon only reads it; Save always uses the normal Save As flow.
    pub path: PathBuf,
    /// Notification values applied only to this editing session.
    #[serde(default, skip_serializing_if = "NotificationOverrides::is_empty")]
    pub notifications: NotificationOverrides,
}

/// Parameters for the idempotent `capture.cancel` operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCancelParams {
    /// If present, cancel only when this is still the active session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
}

/// Parameters for `config.reload`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReloadParams {}

/// The method and typed parameter object carried by a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum RequestBody {
    #[serde(rename = "daemon.ping")]
    DaemonPing(DaemonPingParams),
    #[serde(rename = "daemon.status")]
    DaemonStatus(DaemonStatusParams),
    #[serde(rename = "capture.begin")]
    CaptureBegin(CaptureBeginParams),
    #[serde(rename = "image.open")]
    ImageOpen(ImageOpenParams),
    #[serde(rename = "capture.cancel")]
    CaptureCancel(CaptureCancelParams),
    #[serde(rename = "config.reload")]
    ConfigReload(ConfigReloadParams),
}

impl RequestBody {
    /// Returns the stable method represented by this body.
    pub const fn method(&self) -> RequestMethod {
        match self {
            Self::DaemonPing(_) => RequestMethod::DaemonPing,
            Self::DaemonStatus(_) => RequestMethod::DaemonStatus,
            Self::CaptureBegin(_) => RequestMethod::CaptureBegin,
            Self::ImageOpen(_) => RequestMethod::ImageOpen,
            Self::CaptureCancel(_) => RequestMethod::CaptureCancel,
            Self::ConfigReload(_) => RequestMethod::ConfigReload,
        }
    }
}

/// A complete v2 control request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub protocol: u16,
    pub request_id: Uuid,
    #[serde(flatten)]
    pub body: RequestBody,
}

impl Request {
    /// Constructs a request with a cryptographically random correlation ID.
    pub fn new(body: RequestBody) -> Self {
        Self::with_request_id(Uuid::new_v4(), body)
    }

    /// Constructs a request with a caller-supplied correlation ID.
    pub const fn with_request_id(request_id: Uuid, body: RequestBody) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            request_id,
            body,
        }
    }

    /// Returns the stable method represented by this request.
    pub const fn method(&self) -> RequestMethod {
        self.body.method()
    }

    /// Checks the version and identifiers before the request is dispatched.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolValidationError`] for an unsupported version or nil
    /// request/session identifier.
    pub fn validate(&self) -> Result<(), ProtocolValidationError> {
        validate_protocol(self.protocol)?;
        validate_request_id(self.request_id)?;

        if let RequestBody::CaptureCancel(CaptureCancelParams {
            session_id: Some(session_id),
        }) = &self.body
            && session_id.is_nil()
        {
            return Err(ProtocolValidationError::NilSessionId);
        }

        if let RequestBody::ImageOpen(ImageOpenParams { path, .. }) = &self.body {
            if !path.is_absolute() {
                return Err(ProtocolValidationError::ImportPathNotAbsolute);
            }
            if path
                .components()
                .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
            {
                return Err(ProtocolValidationError::UnsafeImportPath);
            }
        }

        Ok(())
    }
}

/// Daemon lifecycle state exposed through status and capture responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonState {
    Starting,
    Idle,
    Capturing,
    Mapping,
    Editing,
    Finalizing,
    Stopping,
    Failed,
}

/// The selected output-capture implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackend {
    X11,
    ExtImageCopy,
    WlrScreencopy,
    Portal,
}

/// Runtime health of a capture backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendHealth {
    Healthy,
    Degraded,
    Unhealthy,
    Unavailable,
}

/// Selected backend and its advertised protocol version and health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<CaptureBackend>,
    pub health: BackendHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// A compositor or process capability reported by `daemon.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityName {
    X11,
    WlCompositor,
    WlShm,
    SeatPointer,
    SeatKeyboard,
    Output,
    WlrLayerShell,
    Viewporter,
    ExtImageCaptureSource,
    ExtImageCopyCapture,
    WlrScreencopy,
    FractionalScale,
    XdgOutput,
    ExtDataControl,
    WlrDataControl,
    LinuxDmabuf,
    ColorManagement,
    TextInput,
    XdgShell,
}

/// Availability and version information for one capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub name: CapabilityName,
    pub mandatory: bool,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Successful `daemon.ping` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonPingResult {
    pub ready: bool,
    pub daemon_version: String,
    pub protocol: ProtocolRange,
}

/// Runtime usability of a daemon-owned optional Wayland service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeServiceStatus {
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Aggregate accounting for memory charged to the shared image budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMemoryStatus {
    pub in_use_bytes: u64,
    pub high_water_bytes: u64,
    pub limit_bytes: u64,
}

/// Successful `daemon.status` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonStatusResult {
    pub daemon_version: String,
    pub protocol: ProtocolRange,
    pub state: DaemonState,
    pub backend: BackendStatus,
    pub capabilities: Vec<Capability>,
    pub clipboard_service: RuntimeServiceStatus,
    pub capture_hotkeys: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey_error: Option<String>,
    pub image_memory: ImageMemoryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ApiError>,
    pub config_generation: u64,
}

/// The one terminal event returned to a waiting capture client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureTerminalEvent {
    Copied,
    Saved,
    SentToPantry,
    /// Rolling Pin acknowledged the exported image with its external pin ID.
    Pinned {
        pin_id: Uuid,
    },
    Cancelled,
    Failed {
        error: ApiError,
    },
}

/// Successful `capture.begin` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureBeginResult {
    pub session_id: Uuid,
    pub state: DaemonState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<CaptureTerminalEvent>,
}

/// Successful `capture.cancel` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCancelResult {
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub state: DaemonState,
}

/// Successful `config.reload` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReloadResult {
    pub reloaded: bool,
    pub config_generation: u64,
}

/// Any successful v2 method result.
///
/// Each variant has a distinct required field set, allowing the result object
/// to stay free of an extra discriminator while remaining strongly typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponseResult {
    Status(DaemonStatusResult),
    Ping(DaemonPingResult),
    CaptureCancel(CaptureCancelResult),
    CaptureBegin(CaptureBeginResult),
    ConfigReload(ConfigReloadResult),
}

/// Stable application and transport error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorCode {
    CaptureBusy,
    ProtocolUnavailable,
    CaptureFailed,
    CaptureTimeout,
    OutputTopologyChanged,
    OverlayFailed,
    ClipboardUnavailable,
    PantryUnavailable,
    SavePermissionDenied,
    SaveNoSpace,
    RenderFailed,
    StrongEffectRenderFailed,
    ResourceLimit,
    InvalidConfig,
    RendererLost,
    WaylandDisconnected,
    InternalInvariant,
    MalformedMessage,
    MessageTooLarge,
    TruncatedMessage,
    RequestTimeout,
    UnsupportedProtocol,
    UnknownMethod,
    InvalidRequest,
    ServerBusy,
    Unauthorized,
}

impl ApiErrorCode {
    /// Whether retrying later without changing the request can be meaningful.
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::CaptureBusy
                | Self::CaptureFailed
                | Self::CaptureTimeout
                | Self::OutputTopologyChanged
                | Self::OverlayFailed
                | Self::ClipboardUnavailable
                | Self::PantryUnavailable
                | Self::SaveNoSpace
                | Self::RenderFailed
                | Self::ResourceLimit
                | Self::RendererLost
                | Self::WaylandDisconnected
                | Self::RequestTimeout
                | Self::ServerBusy
        )
    }
}

/// A bounded, content-free error suitable for returning over control IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{code:?}: {message}")]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, String>,
}

impl ApiError {
    /// Maximum UTF-8 byte length retained by [`ApiError::new`].
    pub const MAX_MESSAGE_LEN: usize = 1_024;

    /// Constructs an error, truncating an unexpectedly long message at a UTF-8
    /// boundary so a diagnostic cannot crowd out the bounded response frame.
    pub fn new(code: ApiErrorCode, message: impl Into<String>) -> Self {
        let mut message = message.into();
        truncate_utf8(&mut message, Self::MAX_MESSAGE_LEN);
        Self {
            code,
            message,
            retryable: code.is_retryable(),
            details: BTreeMap::new(),
        }
    }
}

/// A complete v2 control response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub protocol: u16,
    pub request_id: Uuid,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ResponseResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Response {
    /// Constructs a successful response for `request_id`.
    pub const fn success(request_id: Uuid, result: ResponseResult) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            request_id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Constructs a failed response for `request_id`.
    pub const fn failure(request_id: Uuid, error: ApiError) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            request_id,
            ok: false,
            result: None,
            error: Some(error),
        }
    }

    /// Checks version, correlation ID, and success/error shape invariants.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolValidationError`] when the envelope version or
    /// identifier is invalid, or when result/error fields contradict `ok`.
    pub fn validate(&self) -> Result<(), ProtocolValidationError> {
        validate_protocol(self.protocol)?;
        validate_request_id(self.request_id)?;

        match (self.ok, self.result.is_some(), self.error.is_some()) {
            (true, true, false) | (false, false, true) => Ok(()),
            _ => Err(ProtocolValidationError::InvalidResponseShape),
        }
    }

    /// Converts a validated response into its application result.
    ///
    /// # Errors
    ///
    /// Returns the daemon's [`ApiError`] for a failed response, or a
    /// malformed-message error when the response envelope is inconsistent.
    pub fn into_result(self) -> Result<ResponseResult, ApiError> {
        match (self.ok, self.result, self.error) {
            (true, Some(result), None) => Ok(result),
            (false, None, Some(error)) => Err(error),
            _ => Err(ApiError::new(
                ApiErrorCode::MalformedMessage,
                "response has an invalid success/error shape",
            )),
        }
    }
}

/// Validation failures detected after syntactically valid JSON is decoded.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtocolValidationError {
    #[error("unsupported protocol version {found}; expected {PROTOCOL_VERSION}")]
    UnsupportedProtocol { found: u16 },
    #[error("request_id must not be the nil UUID")]
    NilRequestId,
    #[error("session_id must not be the nil UUID")]
    NilSessionId,
    #[error("image path must be absolute")]
    ImportPathNotAbsolute,
    #[error("image path must not contain '.' or '..' components")]
    UnsafeImportPath,
    #[error("response must contain exactly one matching result or error object")]
    InvalidResponseShape,
}

fn validate_protocol(protocol: u16) -> Result<(), ProtocolValidationError> {
    if protocol == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolValidationError::UnsupportedProtocol { found: protocol })
    }
}

fn validate_request_id(request_id: Uuid) -> Result<(), ProtocolValidationError> {
    if request_id.is_nil() {
        Err(ProtocolValidationError::NilRequestId)
    } else {
        Ok(())
    }
}

fn truncate_utf8(value: &mut String, max_len: usize) {
    if value.len() <= max_len {
        return;
    }

    let mut boundary = max_len;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value.truncate(boundary);
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn request_id() -> Uuid {
        Uuid::parse_str("b2021211-8527-4d8a-bce8-f078516bdf34").unwrap()
    }

    #[test]
    fn reject_direct_pin_fields_even_with_the_current_protocol() {
        for (method, params) in [
            (
                "image.open",
                json!({ "path": "/tmp/image.png", "pin": true }),
            ),
            ("capture.begin", json!({ "wait": false, "pin": true })),
        ] {
            assert!(
                serde_json::from_value::<Request>(json!({
                    "protocol": PROTOCOL_VERSION,
                    "request_id": request_id(),
                    "method": method,
                    "params": params
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn removed_pin_control_method_is_rejected() {
        assert!(
            serde_json::from_value::<Request>(json!({
                "protocol": 2,
                "request_id": request_id(),
                "method": "pins.restore_interaction",
                "params": {}
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<ResponseResult>(json!({ "restored": 2 })).is_err());
    }

    #[test]
    fn image_open_wire_params_only_describe_editor_input() {
        let params: ImageOpenParams =
            serde_json::from_value(json!({ "path": "/tmp/image.png" })).unwrap();
        let value = serde_json::to_value(params).unwrap();
        assert_eq!(value, json!({ "path": "/tmp/image.png" }));
    }

    #[test]
    fn status_requires_current_service_fields_and_rejects_pin_state() {
        let status = json!({
            "daemon_version": "0.1.0",
            "protocol": { "min": 2, "max": 2 },
            "state": "idle",
            "backend": { "health": "unavailable" },
            "capabilities": [],
            "clipboard_service": { "usable": true },
            "capture_hotkeys": 0,
            "image_memory": { "in_use_bytes": 0, "high_water_bytes": 100, "limit_bytes": 200 },
            "config_generation": 1
        });
        serde_json::from_value::<DaemonStatusResult>(status.clone()).unwrap();
        for key in ["clipboard_service", "capture_hotkeys", "image_memory"] {
            let mut incomplete = status.clone();
            incomplete.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<DaemonStatusResult>(incomplete).is_err());
        }
        let mut invalid = status;
        invalid["pin_count"] = json!(3);
        assert!(serde_json::from_value::<DaemonStatusResult>(invalid).is_err());
    }

    #[test]
    fn capture_request_matches_the_v2_wire_shape() {
        let request = Request::with_request_id(
            request_id(),
            RequestBody::CaptureBegin(CaptureBeginParams {
                wait: false,
                notifications: NotificationOverrides::default(),
            }),
        );
        let value = serde_json::to_value(request).unwrap();

        assert_eq!(
            value,
            json!({
                "protocol": 2,
                "request_id": "b2021211-8527-4d8a-bce8-f078516bdf34",
                "method": "capture.begin",
                "params": { "wait": false }
            })
        );
    }

    #[test]
    fn capture_notification_overrides_use_an_additive_wire_field() {
        let request = Request::with_request_id(
            request_id(),
            RequestBody::CaptureBegin(CaptureBeginParams {
                wait: true,
                notifications: NotificationOverrides {
                    enabled: Some(false),
                    timeout_ms: Some(8_000),
                    copy: NotificationActionOverrides {
                        enabled: Some(true),
                        title: Some(String::new()),
                        body: Some("Copied: {message}".to_owned()),
                        timeout_ms: Some(1_000),
                    },
                    save: NotificationActionOverrides::default(),
                },
            }),
        );
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["params"]["notifications"]["enabled"], false);
        assert_eq!(value["params"]["notifications"]["timeout_ms"], 8_000);
        assert_eq!(value["params"]["notifications"]["copy"]["enabled"], true);
        assert_eq!(value["params"]["notifications"]["copy"]["title"], "");
        assert_eq!(
            value["params"]["notifications"]["copy"]["body"],
            "Copied: {message}"
        );
        assert_eq!(
            value["params"]["notifications"]["copy"]["timeout_ms"],
            1_000
        );
        assert!(value["params"]["notifications"].get("save").is_none());
    }

    #[test]
    fn imported_image_request_round_trips_and_requires_a_safe_absolute_path() {
        let request = Request::with_request_id(
            request_id(),
            RequestBody::ImageOpen(ImageOpenParams {
                path: PathBuf::from("/tmp/source.png"),
                notifications: NotificationOverrides::default(),
            }),
        );
        request.validate().unwrap();
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["method"], "image.open");
        assert_eq!(value["params"]["path"], "/tmp/source.png");
        let decoded: Request = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, request);

        let relative = Request::with_request_id(
            request_id(),
            RequestBody::ImageOpen(ImageOpenParams {
                path: PathBuf::from("source.png"),
                notifications: NotificationOverrides::default(),
            }),
        );
        assert_eq!(
            relative.validate(),
            Err(ProtocolValidationError::ImportPathNotAbsolute)
        );

        let traversing = Request::with_request_id(
            request_id(),
            RequestBody::ImageOpen(ImageOpenParams {
                path: PathBuf::from("/tmp/../source.png"),
                notifications: NotificationOverrides::default(),
            }),
        );
        assert_eq!(
            traversing.validate(),
            Err(ProtocolValidationError::UnsafeImportPath)
        );
    }

    #[test]
    fn additive_request_fields_are_ignored_in_v2() {
        let request: Request = serde_json::from_value(json!({
            "protocol": 2,
            "request_id": request_id(),
            "method": "daemon.ping",
            "params": { "future_parameter": true },
            "future_envelope_field": 42
        }))
        .unwrap();

        assert_eq!(request.method(), RequestMethod::DaemonPing);
        request.validate().unwrap();
    }

    #[test]
    fn unknown_method_is_rejected() {
        let error = serde_json::from_value::<Request>(json!({
            "protocol": 2,
            "request_id": request_id(),
            "method": "filesystem.read",
            "params": {}
        }))
        .unwrap_err();

        assert!(error.to_string().contains("unknown variant"));
    }

    #[test]
    fn request_rejects_unsupported_version_and_nil_ids() {
        let mut request =
            Request::with_request_id(request_id(), RequestBody::DaemonPing(DaemonPingParams {}));
        request.protocol = 3;
        assert_eq!(
            request.validate(),
            Err(ProtocolValidationError::UnsupportedProtocol { found: 3 })
        );

        request.protocol = 2;
        request.request_id = Uuid::nil();
        assert_eq!(
            request.validate(),
            Err(ProtocolValidationError::NilRequestId)
        );
    }

    #[test]
    fn cancel_rejects_a_nil_session_id() {
        let request = Request::with_request_id(
            request_id(),
            RequestBody::CaptureCancel(CaptureCancelParams {
                session_id: Some(Uuid::nil()),
            }),
        );
        assert_eq!(
            request.validate(),
            Err(ProtocolValidationError::NilSessionId)
        );
    }

    #[test]
    fn response_matches_the_documented_success_shape() {
        let session_id = Uuid::parse_str("a7f73e70-d745-4328-b8e3-69416431f77b").unwrap();
        let response = Response::success(
            request_id(),
            ResponseResult::CaptureBegin(CaptureBeginResult {
                session_id,
                state: DaemonState::Editing,
                terminal: None,
            }),
        );
        let value = serde_json::to_value(response).unwrap();

        assert_eq!(value["protocol"], Value::from(2));
        assert_eq!(value["request_id"], Value::from(request_id().to_string()));
        assert_eq!(value["ok"], Value::from(true));
        assert_eq!(
            value["result"]["session_id"],
            Value::from(session_id.to_string())
        );
        assert_eq!(value["result"]["state"], Value::from("editing"));
        assert!(value.get("error").is_none());
    }

    #[test]
    fn pinned_terminal_event_retains_the_external_pin_identifier() {
        let event = CaptureTerminalEvent::Pinned {
            pin_id: Uuid::parse_str("ddcbd4d7-b827-4276-ac9a-f4d1c64f137d").unwrap(),
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            json!({
                "kind": "pinned",
                "pin_id": "ddcbd4d7-b827-4276-ac9a-f4d1c64f137d"
            })
        );
        assert_eq!(
            serde_json::from_value::<CaptureTerminalEvent>(value).unwrap(),
            event
        );
    }

    #[test]
    fn all_response_result_variants_round_trip() {
        let error = ApiError::new(ApiErrorCode::CaptureFailed, "capture failed");
        let capabilities = vec![Capability {
            name: CapabilityName::WlCompositor,
            mandatory: true,
            available: true,
            advertised_version: Some(6),
            diagnostic: None,
        }];
        let results = [
            ResponseResult::Ping(DaemonPingResult {
                ready: true,
                daemon_version: "0.1.0".into(),
                protocol: ProtocolRange::default(),
            }),
            ResponseResult::Status(DaemonStatusResult {
                daemon_version: "0.1.0".into(),
                protocol: ProtocolRange::default(),
                state: DaemonState::Idle,
                backend: BackendStatus {
                    selected: Some(CaptureBackend::ExtImageCopy),
                    health: BackendHealth::Healthy,
                    protocol_version: Some(1),
                    diagnostic: None,
                },
                capabilities,
                capture_hotkeys: 0,
                hotkey_error: None,
                clipboard_service: RuntimeServiceStatus {
                    usable: true,
                    diagnostic: None,
                },
                image_memory: ImageMemoryStatus {
                    in_use_bytes: 4_096,
                    high_water_bytes: 8_192,
                    limit_bytes: 16_384,
                },
                active_session_id: None,
                last_error: Some(error.clone()),
                config_generation: 3,
            }),
            ResponseResult::CaptureBegin(CaptureBeginResult {
                session_id: Uuid::new_v4(),
                state: DaemonState::Editing,
                terminal: None,
            }),
            ResponseResult::CaptureCancel(CaptureCancelResult {
                cancelled: true,
                session_id: Some(Uuid::new_v4()),
                state: DaemonState::Idle,
            }),
            ResponseResult::ConfigReload(ConfigReloadResult {
                reloaded: true,
                config_generation: 4,
            }),
        ];

        for result in results {
            let response = Response::success(request_id(), result);
            let encoded = serde_json::to_vec(&response).unwrap();
            let decoded: Response = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(decoded, response);
            decoded.validate().unwrap();
        }
    }

    #[test]
    fn response_shape_and_version_are_validated() {
        let invalid = Response {
            protocol: 2,
            request_id: request_id(),
            ok: true,
            result: None,
            error: None,
        };
        assert_eq!(
            invalid.validate(),
            Err(ProtocolValidationError::InvalidResponseShape)
        );

        let mut wrong_version = Response::failure(
            request_id(),
            ApiError::new(ApiErrorCode::UnknownMethod, "unknown method"),
        );
        wrong_version.protocol = 0;
        assert!(matches!(
            wrong_version.validate(),
            Err(ProtocolValidationError::UnsupportedProtocol { found: 0, .. })
        ));
    }

    #[test]
    fn api_error_messages_are_utf8_safely_bounded() {
        let message = "x".repeat(ApiError::MAX_MESSAGE_LEN - 1) + "🦀";
        let error = ApiError::new(ApiErrorCode::InternalInvariant, message);

        assert!(error.message.len() <= ApiError::MAX_MESSAGE_LEN);
        assert!(error.message.is_char_boundary(error.message.len()));
        assert!(!error.retryable);
    }
}
