//! Safe Wayland discovery and capture transactions for `Cookie Cutter`.
//!
//! Registry advertisement remains distinct from runtime proof. Both the
//! preferred ext image-copy backend and the wlr fallback expose bounded,
//! all-output `wl_shm` transactions without silently falling back.

mod capability;
mod capture;
mod discovery;
mod ext_capture;
mod output;

pub use capability::{
    AdvertisedGlobal, BackendCandidate, BackendHealth, BackendHealthState, BackendPreference,
    BackendRejection, CapabilityReport, CaptureBackend, CaptureBackendSelection,
    CaptureBackendSelectionError, GlobalInstance, KnownProtocol, MandatoryCapability,
    MissingMandatoryCapability, ProtocolSupport,
};
pub use capture::{
    BudgetedCaptureTransaction, CaptureBytes, CaptureDamage, CaptureError, CaptureFrame,
    CaptureFrameLayout, CaptureOptions, CaptureTransaction, ExtCaptureFailureReason,
    PresentationTimestamp, ShmPixelFormat, WlrCaptureError, WlrCaptureOptions,
};
pub use discovery::{
    DEFAULT_DISCOVERY_TIMEOUT, DiscoveryEvent, DiscoverySnapshot, WaylandDiscovery,
};
pub use output::{OutputInfo, OutputMode, OutputSubpixel, OutputTransform, SeatInfo};
pub use ovenling_crossplatform::clipboard::{
    ClipboardBackend, ClipboardEvent, ClipboardFailure, ClipboardLifecycle, ClipboardService,
    ClipboardServiceConfig, ClipboardServiceError, ClipboardStatus, CoreClipboardConnection,
    CoreClipboardRequest, ExternalClipboardOwner,
};
pub use ovenling_wayland::{
    DiscoveryError, WaylandSetupInterruption, WaylandSetupWatchdog, WaylandSetupWatchdogError,
    WaylandSetupWatchdogOutcome, connect_wayland_to_env_cancellable,
    connect_wayland_to_env_with_timeout,
};
