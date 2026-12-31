use std::{
    collections::BTreeMap,
    fmt,
    io::ErrorKind,
    os::fd::{AsFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use cookie_cutter_core::{
    ImageMemoryBudget, ImageMemoryReservation, MemoryError, protected_mapping_allocation_bytes,
};
use cookie_cutter_shared_memory::FrameBuilder;
#[cfg(target_os = "linux")]
use memmap2::Advice;
use memmap2::MmapMut;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create},
    io::{Errno, pread},
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
    protocol::{wl_buffer, wl_shm, wl_shm_pool},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

use crate::{
    CaptureBackend, KnownProtocol, OutputInfo, OutputTransform, WaylandDiscovery,
    discovery::DiscoveryState,
};

const MIN_CAPTURE_TIMEOUT: Duration = Duration::from_millis(1);
const MAX_CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Resource and behavior limits for one all-output capture transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WlrCaptureOptions {
    /// Whether the compositor should include the cursor in captured frames.
    pub overlay_cursor: bool,
    /// Deadline for the complete all-output transaction.
    pub timeout: Duration,
    /// Maximum number of outputs accepted in one transaction.
    pub max_outputs: usize,
    /// Maximum width or height of one frame.
    pub max_dimension: u32,
    /// Maximum total physical pixels across all output frames.
    pub max_total_pixels: u64,
    /// Maximum shared-memory allocation for one frame.
    pub max_frame_bytes: u64,
    /// Maximum combined frame-backing and owned-byte memory at any instant.
    pub max_transaction_bytes: u64,
}

impl Default for WlrCaptureOptions {
    fn default() -> Self {
        Self {
            overlay_cursor: false,
            timeout: Duration::from_millis(1_500),
            max_outputs: 32,
            max_dimension: 65_535,
            max_total_pixels: 128_000_000,
            max_frame_bytes: 512 * 1024 * 1024,
            max_transaction_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl WlrCaptureOptions {
    pub(crate) fn validate(self) -> Result<Self, WlrCaptureError> {
        if !(MIN_CAPTURE_TIMEOUT..=MAX_CAPTURE_TIMEOUT).contains(&self.timeout) {
            return Err(WlrCaptureError::InvalidOptions {
                reason: format!(
                    "timeout must be between {} ms and {} ms",
                    MIN_CAPTURE_TIMEOUT.as_millis(),
                    MAX_CAPTURE_TIMEOUT.as_millis()
                ),
            });
        }
        if self.max_outputs == 0 {
            return Err(WlrCaptureError::InvalidOptions {
                reason: "max_outputs must be greater than zero".to_owned(),
            });
        }
        if self.max_dimension == 0 {
            return Err(WlrCaptureError::InvalidOptions {
                reason: "max_dimension must be greater than zero".to_owned(),
            });
        }
        if self.max_total_pixels == 0 {
            return Err(WlrCaptureError::InvalidOptions {
                reason: "max_total_pixels must be greater than zero".to_owned(),
            });
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes > i32::MAX as u64 {
            return Err(WlrCaptureError::InvalidOptions {
                reason: format!(
                    "max_frame_bytes must be between 1 and {} for wl_shm",
                    i32::MAX
                ),
            });
        }
        if self.max_transaction_bytes < self.max_frame_bytes {
            return Err(WlrCaptureError::InvalidOptions {
                reason: "max_transaction_bytes must be at least max_frame_bytes".to_owned(),
            });
        }
        Ok(self)
    }
}

/// Backend-neutral name for the capture limits used by both implementations.
pub type CaptureOptions = WlrCaptureOptions;

/// Backend-neutral name for capture transaction failures.
pub type CaptureError = WlrCaptureError;

/// A `wl_shm.format` value retained without assuming a byte channel order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "raw", rename_all = "snake_case")]
pub enum ShmPixelFormat {
    /// Core Wayland little-endian ARGB8888.
    Argb8888,
    /// Core Wayland little-endian XRGB8888.
    Xrgb8888,
    /// DRM fourcc ABGR8888.
    Abgr8888,
    /// DRM fourcc XBGR8888.
    Xbgr8888,
    /// DRM fourcc RGBA8888.
    Rgba8888,
    /// DRM fourcc RGBX8888.
    Rgbx8888,
    /// DRM fourcc BGRA8888.
    Bgra8888,
    /// DRM fourcc BGRX8888.
    Bgrx8888,
    /// Another format recognized by the linked Wayland protocol bindings.
    Other(u32),
}

impl ShmPixelFormat {
    /// Numeric `wl_shm.format` code.
    #[must_use]
    pub const fn code(self) -> u32 {
        match self {
            Self::Argb8888 => 0,
            Self::Xrgb8888 => 1,
            Self::Abgr8888 => 0x3432_4241,
            Self::Xbgr8888 => 0x3432_4258,
            Self::Rgba8888 => 0x3432_4152,
            Self::Rgbx8888 => 0x3432_5852,
            Self::Bgra8888 => 0x3432_4142,
            Self::Bgrx8888 => 0x3432_5842,
            Self::Other(raw) => raw,
        }
    }
}

pub(crate) fn map_shm_format(format: wl_shm::Format) -> ShmPixelFormat {
    match format {
        wl_shm::Format::Argb8888 => ShmPixelFormat::Argb8888,
        wl_shm::Format::Xrgb8888 => ShmPixelFormat::Xrgb8888,
        wl_shm::Format::Abgr8888 => ShmPixelFormat::Abgr8888,
        wl_shm::Format::Xbgr8888 => ShmPixelFormat::Xbgr8888,
        wl_shm::Format::Rgba8888 => ShmPixelFormat::Rgba8888,
        wl_shm::Format::Rgbx8888 => ShmPixelFormat::Rgbx8888,
        wl_shm::Format::Bgra8888 => ShmPixelFormat::Bgra8888,
        wl_shm::Format::Bgrx8888 => ShmPixelFormat::Bgrx8888,
        _ => ShmPixelFormat::Other(format as u32),
    }
}

/// Validated shared-memory layout for a captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureFrameLayout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: ShmPixelFormat,
}

impl CaptureFrameLayout {
    /// Total number of bytes in the compositor-provided layout.
    #[must_use]
    pub fn byte_len(self) -> u64 {
        u64::from(self.stride) * u64::from(self.height)
    }

    pub(crate) fn checked(
        width: u32,
        height: u32,
        stride: u32,
        format: ShmPixelFormat,
        options: WlrCaptureOptions,
    ) -> Result<Self, WlrCaptureError> {
        if width == 0 || height == 0 || stride == 0 {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: "width, height, and stride must be non-zero".to_owned(),
            });
        }
        if width > options.max_dimension || height > options.max_dimension {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: format!(
                    "frame dimensions {width}x{height} exceed the configured {} pixel limit",
                    options.max_dimension
                ),
            });
        }
        if width > i32::MAX as u32 || height > i32::MAX as u32 || stride > i32::MAX as u32 {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: "frame dimensions or stride exceed wl_shm signed integer limits".to_owned(),
            });
        }
        let layout = Self {
            width,
            height,
            stride,
            format,
        };
        let minimum_stride = match format {
            ShmPixelFormat::Argb8888
            | ShmPixelFormat::Xrgb8888
            | ShmPixelFormat::Abgr8888
            | ShmPixelFormat::Xbgr8888
            | ShmPixelFormat::Rgba8888
            | ShmPixelFormat::Rgbx8888
            | ShmPixelFormat::Bgra8888
            | ShmPixelFormat::Bgrx8888 => width.checked_mul(4),
            ShmPixelFormat::Other(raw) => {
                return Err(WlrCaptureError::InvalidFrame {
                    output_registry_name: None,
                    reason: format!("unsupported wl_shm format 0x{raw:08x}"),
                });
            }
        }
        .ok_or_else(|| WlrCaptureError::InvalidFrame {
            output_registry_name: None,
            reason: "minimum frame stride overflowed".to_owned(),
        })?;
        if stride < minimum_stride {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: format!(
                    "frame stride {stride} is smaller than {minimum_stride} bytes for {width} pixels"
                ),
            });
        }
        let byte_len = layout.byte_len();
        if byte_len > options.max_frame_bytes || byte_len > i32::MAX as u64 {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: format!(
                    "frame needs {byte_len} bytes, above the configured or wl_shm limit"
                ),
            });
        }
        Ok(layout)
    }
}

/// Presentation time reported by the selected capture protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationTimestamp {
    pub seconds: u64,
    pub nanoseconds: u32,
}

impl PresentationTimestamp {
    pub(crate) fn checked(
        seconds_high: u32,
        seconds_low: u32,
        nanoseconds: u32,
    ) -> Result<Self, WlrCaptureError> {
        if nanoseconds >= 1_000_000_000 {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: format!("invalid presentation nanoseconds value {nanoseconds}"),
            });
        }
        Ok(Self {
            seconds: (u64::from(seconds_high) << 32) | u64::from(seconds_low),
            nanoseconds,
        })
    }

    fn total_nanoseconds(self) -> u128 {
        u128::from(self.seconds) * 1_000_000_000 + u128::from(self.nanoseconds)
    }
}

/// One validated damaged rectangle reported for a captured buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureDamage {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Runtime failure reason reported by an ext image-copy frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "raw", rename_all = "snake_case")]
pub enum ExtCaptureFailureReason {
    Unknown,
    BufferConstraints,
    Stopped,
    Unrecognized(u32),
}

/// Owned raw capture bytes kept in a core-dump-excluded anonymous mapping
/// where the platform supports it.
///
/// The payload is best-effort zeroed before its backing allocation is
/// released. This does not promise formal erasure from swap, kernel buffers,
/// allocator copies, compositor memory, or device memory.
/// A resource-starved heap fallback is wiped but cannot be marked
/// `MADV_DONTDUMP` through safe Rust APIs.
pub struct CaptureBytes {
    storage: CaptureByteStorage,
}

enum CaptureByteStorage {
    Private(FrameBuilder),
    Mapped {
        bytes: MmapMut,
        logical_len: usize,
        dump_excluded: bool,
    },
    Heap(Vec<u8>),
}

impl CaptureBytes {
    /// Allocate private readback storage. This is never the compositor's
    /// writable buffer. Packed frames can be converted and sealed in place.
    #[must_use]
    pub fn zeroed(length: usize) -> Self {
        if let Ok(frame) = FrameBuilder::new(length) {
            return Self {
                storage: CaptureByteStorage::Private(frame),
            };
        }
        let storage = match protected_mapping(length) {
            Some((bytes, dump_excluded)) => CaptureByteStorage::Mapped {
                bytes,
                logical_len: length,
                dump_excluded,
            },
            None => CaptureByteStorage::Heap(vec![0; length]),
        };
        Self { storage }
    }

    /// Moves initialized bytes into protected storage when possible.
    ///
    /// The source allocation is wiped before release after a successful move
    /// into an anonymous mapping. If mapping fails, the original heap
    /// allocation remains owned and is still wiped when this value drops.
    #[must_use]
    pub fn from_vec(mut source: Vec<u8>) -> Self {
        let Some((mut bytes, dump_excluded)) = protected_mapping(source.len()) else {
            return Self {
                storage: CaptureByteStorage::Heap(source),
            };
        };
        bytes[..source.len()].copy_from_slice(&source);
        best_effort_wipe(&mut source);
        Self {
            storage: CaptureByteStorage::Mapped {
                bytes,
                logical_len: source.len(),
                dump_excluded,
            },
        }
    }

    fn from_slice(source: &[u8]) -> Self {
        let Some((mut bytes, dump_excluded)) = protected_mapping(source.len()) else {
            return Self {
                storage: CaptureByteStorage::Heap(source.to_vec()),
            };
        };
        bytes[..source.len()].copy_from_slice(source);
        Self {
            storage: CaptureByteStorage::Mapped {
                bytes,
                logical_len: source.len(),
                dump_excluded,
            },
        }
    }

    /// Transfer the private readback mapping, leaving an empty payload.
    /// Other storage remains intact for the copying conversion path.
    pub fn take_builder(&mut self) -> Option<FrameBuilder> {
        if !matches!(self.storage, CaptureByteStorage::Private(_)) {
            return None;
        }
        let CaptureByteStorage::Private(frame) =
            std::mem::replace(&mut self.storage, CaptureByteStorage::Heap(Vec::new()))
        else {
            unreachable!()
        };
        Some(frame)
    }

    /// Bytes retained by the backing allocation.
    #[must_use]
    pub fn capacity(&self) -> usize {
        match &self.storage {
            CaptureByteStorage::Private(frame) => {
                protected_mapping_allocation_bytes(frame.as_ref().len() as u64)
                    .and_then(|bytes| usize::try_from(bytes).ok())
                    .unwrap_or(usize::MAX)
            }
            CaptureByteStorage::Mapped { bytes, .. } => bytes.len(),
            CaptureByteStorage::Heap(bytes) => bytes.capacity(),
        }
    }

    fn as_slice(&self) -> &[u8] {
        match &self.storage {
            CaptureByteStorage::Private(frame) => frame.as_ref(),
            CaptureByteStorage::Mapped {
                bytes, logical_len, ..
            } => &bytes[..*logical_len],
            CaptureByteStorage::Heap(bytes) => bytes,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match &mut self.storage {
            CaptureByteStorage::Private(frame) => frame.as_mut_slice(),
            CaptureByteStorage::Mapped {
                bytes, logical_len, ..
            } => &mut bytes[..*logical_len],
            CaptureByteStorage::Heap(bytes) => bytes,
        }
    }

    fn dump_excluded(&self) -> bool {
        if let CaptureByteStorage::Private(frame) = &self.storage {
            return frame.dump_excluded();
        }
        matches!(
            self.storage,
            CaptureByteStorage::Mapped {
                dump_excluded: true,
                ..
            }
        )
    }
}

impl From<Vec<u8>> for CaptureBytes {
    fn from(source: Vec<u8>) -> Self {
        Self::from_vec(source)
    }
}

impl Clone for CaptureBytes {
    fn clone(&self) -> Self {
        Self::from_slice(self.as_slice())
    }
}

impl fmt::Debug for CaptureBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CaptureBytes")
            .field("length", &self.len())
            .field("allocation_bytes", &self.capacity())
            .field("dump_excluded", &self.dump_excluded())
            .finish_non_exhaustive()
    }
}

impl PartialEq for CaptureBytes {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for CaptureBytes {}

impl std::ops::Deref for CaptureBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl std::ops::DerefMut for CaptureBytes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl AsRef<[u8]> for CaptureBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl AsMut<[u8]> for CaptureBytes {
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Drop for CaptureBytes {
    fn drop(&mut self) {
        // FrameBuilder wipes its own unpublished mapping on drop.
        if !matches!(self.storage, CaptureByteStorage::Private(_)) {
            best_effort_wipe(self.as_mut_slice());
        }
    }
}

fn protected_mapping(length: usize) -> Option<(MmapMut, bool)> {
    let payload_bytes = u64::try_from(length).ok()?;
    let allocation_bytes = protected_mapping_allocation_bytes(payload_bytes)?;
    let allocation_bytes = usize::try_from(allocation_bytes).ok()?;
    let bytes = MmapMut::map_anon(allocation_bytes).ok()?;
    let dump_excluded = exclude_from_core_dumps(&bytes);
    Some((bytes, dump_excluded))
}

#[cfg(target_os = "linux")]
fn exclude_from_core_dumps(bytes: &MmapMut) -> bool {
    let _ = bytes.advise(Advice::NoHugePage);
    bytes.advise(Advice::DontDump).is_ok()
}

#[cfg(not(target_os = "linux"))]
fn exclude_from_core_dumps(_bytes: &MmapMut) -> bool {
    false
}

fn best_effort_wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(&*bytes);
}

/// One immutable, top-to-bottom frame from an all-output transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureFrame {
    /// Stable ordering within this transaction.
    pub transaction_index: usize,
    /// Output metadata captured before requests were sent.
    pub output: OutputInfo,
    pub layout: CaptureFrameLayout,
    /// Transform the compositor applied to the buffer contents.
    pub buffer_transform: OutputTransform,
    /// Whether the source buffer carried wlr's `y_invert` flag.
    ///
    /// `bytes` have already been normalized to top-to-bottom row order.
    pub source_y_inverted: bool,
    /// All protocol flag bits, including bits unknown to this client version.
    pub source_flags: u32,
    pub presentation_timestamp: PresentationTimestamp,
    /// Damage metadata reported by the backend, in buffer coordinates.
    pub damage: Vec<CaptureDamage>,
    /// `stride * height` bytes, including any compositor-provided row padding.
    pub bytes: CaptureBytes,
}

/// Complete result of one all-output capture transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTransaction {
    pub backend: CaptureBackend,
    pub topology_generation: u64,
    /// Frames ordered by their transaction-local output index.
    pub frames: Vec<CaptureFrame>,
}

/// Capture result whose owned frame bytes remain charged to a shared process budget.
#[derive(Debug, Clone)]
pub struct BudgetedCaptureTransaction {
    pub(crate) transaction: CaptureTransaction,
    pub(crate) reservation: ImageMemoryReservation,
}

impl BudgetedCaptureTransaction {
    /// Charges an existing transaction's owned frame bytes to `memory_budget`.
    ///
    /// # Errors
    ///
    /// Returns an error if frame lengths overflow the counter or the aggregate
    /// shared budget has insufficient capacity.
    pub fn try_new(
        transaction: CaptureTransaction,
        memory_budget: &ImageMemoryBudget,
    ) -> Result<Self, WlrCaptureError> {
        let bytes = transaction.frames.iter().try_fold(0_u64, |total, frame| {
            total
                .checked_add(u64::try_from(frame.bytes.capacity()).unwrap_or(u64::MAX))
                .ok_or(WlrCaptureError::ImageMemoryBudgetExceeded {
                    required: u64::MAX,
                    limit: memory_budget.limit(),
                })
        })?;
        let reservation = memory_budget
            .try_reserve(bytes)
            .map_err(image_memory_error)?;
        Ok(Self {
            transaction,
            reservation,
        })
    }

    #[must_use]
    pub const fn transaction(&self) -> &CaptureTransaction {
        &self.transaction
    }

    #[must_use]
    pub fn memory_reservation(&self) -> ImageMemoryReservation {
        self.reservation.clone()
    }

    #[must_use]
    pub fn into_unbudgeted(self) -> CaptureTransaction {
        self.transaction
    }
}

impl std::ops::Deref for BudgetedCaptureTransaction {
    type Target = CaptureTransaction;

    fn deref(&self) -> &Self::Target {
        &self.transaction
    }
}

impl CaptureTransaction {
    /// Maximum presentation-time difference between any two captured outputs.
    #[must_use]
    pub fn presentation_skew(&self) -> Duration {
        let Some(minimum) = self
            .frames
            .iter()
            .map(|frame| frame.presentation_timestamp.total_nanoseconds())
            .min()
        else {
            return Duration::ZERO;
        };
        let maximum = self
            .frames
            .iter()
            .map(|frame| frame.presentation_timestamp.total_nanoseconds())
            .max()
            .unwrap_or(minimum);
        let difference = maximum - minimum;
        Duration::new(
            u64::try_from(difference / 1_000_000_000).unwrap_or(u64::MAX),
            u32::try_from(difference % 1_000_000_000).unwrap_or(999_999_999),
        )
    }
}

/// Failure of a bounded, all-output capture transaction.
#[derive(Error)]
pub enum WlrCaptureError {
    #[error("the requested capture backend is not implemented: {backend:?}")]
    BackendNotImplemented { backend: CaptureBackend },
    #[error("the compositor does not advertise {interface}")]
    BackendUnavailable { interface: &'static str },
    #[error("a capture transaction is already active")]
    AlreadyActive,
    #[error("there are no active outputs to capture")]
    NoOutputs,
    #[error("capture options are invalid")]
    InvalidOptions { reason: String },
    #[error("capture output count {count} exceeds the configured limit {limit}")]
    TooManyOutputs { count: usize, limit: usize },
    #[error("invalid capture frame{output}", output = output_suffix(*output_registry_name))]
    InvalidFrame {
        output_registry_name: Option<u32>,
        reason: String,
    },
    #[error("the compositor failed capture for output registry name {output_registry_name}")]
    FrameFailed { output_registry_name: u32 },
    #[error("the ext image-copy session stopped for output registry name {output_registry_name}")]
    ExtSessionStopped { output_registry_name: u32 },
    #[error("ext image-copy failed for output registry name {output_registry_name}: {reason:?}")]
    ExtFrameFailed {
        output_registry_name: u32,
        reason: ExtCaptureFailureReason,
    },
    #[error(
        "ext image-copy buffer constraints changed after submission for output registry name {output_registry_name}"
    )]
    ExtConstraintsChanged { output_registry_name: u32 },
    #[error("capture exceeded its transaction memory limit of {limit} bytes")]
    TransactionTooLarge { limit: u64 },
    #[error("capture exceeded the shared image-memory budget: required {required}, limit {limit}")]
    ImageMemoryBudgetExceeded { required: u64, limit: u64 },
    #[error("capture exceeded its transaction limit of {limit} physical pixels")]
    TransactionTooManyPixels { limit: u64 },
    #[error(
        "output topology changed during capture (generation {started_generation} -> {current_generation})"
    )]
    TopologyChanged {
        started_generation: u64,
        current_generation: u64,
    },
    #[error("capture timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u128 },
    #[error("capture was cancelled")]
    Cancelled,
    #[error("Wayland capture I/O failed during {operation}")]
    Io {
        operation: &'static str,
        message: String,
    },
    #[error("Wayland event dispatch failed during capture")]
    Dispatch { message: String },
}

impl fmt::Debug for WlrCaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

fn output_suffix(output_registry_name: Option<u32>) -> String {
    output_registry_name.map_or_else(String::new, |name| format!(" for output {name}"))
}

pub(crate) fn normalize_rows(
    mut bytes: CaptureBytes,
    stride: usize,
    height: usize,
    y_inverted: bool,
) -> CaptureBytes {
    if !y_inverted || height < 2 {
        return bytes;
    }
    for top in 0..(height / 2) {
        let bottom = height - 1 - top;
        let (prefix, suffix) = bytes.split_at_mut(bottom * stride);
        prefix[top * stride..(top + 1) * stride].swap_with_slice(&mut suffix[..stride]);
    }
    bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CaptureFrameKey {
    transaction_id: u64,
    output_registry_name: u32,
}

#[derive(Debug)]
pub(crate) struct SharedMemoryBacking {
    pub(crate) fd: OwnedFd,
    pub(crate) buffer: wl_buffer::WlBuffer,
}

#[derive(Debug)]
struct PendingLayout {
    public: CaptureFrameLayout,
    wire_format: wl_shm::Format,
}

#[derive(Debug)]
struct PendingFrame {
    transaction_index: usize,
    output: OutputInfo,
    frame: Option<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1>,
    layout: Option<PendingLayout>,
    backing: Option<SharedMemoryBacking>,
    source_flags: u32,
    result: Option<CaptureFrame>,
}

/// Protocol objects and shared-memory resources for an in-flight transaction.
#[derive(Debug)]
pub(crate) struct ActiveWlrCapture {
    id: u64,
    topology_generation: u64,
    options: WlrCaptureOptions,
    manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    shm: wl_shm::WlShm,
    frames: BTreeMap<u32, PendingFrame>,
    allocated_bytes: u64,
    allocated_pixels: u64,
    largest_frame_bytes: u64,
    memory_reservation: ImageMemoryReservation,
    cancel: Arc<AtomicBool>,
    failure: Option<WlrCaptureError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResourceUsage {
    pub(crate) bytes: u64,
    pub(crate) pixels: u64,
    pub(crate) largest_frame_bytes: u64,
}

pub(crate) fn reserve_resources(
    current: ResourceUsage,
    layout: CaptureFrameLayout,
    options: WlrCaptureOptions,
) -> Result<ResourceUsage, WlrCaptureError> {
    let pixels = current
        .pixels
        .checked_add(u64::from(layout.width) * u64::from(layout.height))
        .filter(|pixels| *pixels <= options.max_total_pixels)
        .ok_or(WlrCaptureError::TransactionTooManyPixels {
            limit: options.max_total_pixels,
        })?;
    let owned_bytes = protected_mapping_allocation_bytes(layout.byte_len()).ok_or(
        WlrCaptureError::TransactionTooLarge {
            limit: options.max_transaction_bytes,
        },
    )?;
    let bytes =
        current
            .bytes
            .checked_add(owned_bytes)
            .ok_or(WlrCaptureError::TransactionTooLarge {
                limit: options.max_transaction_bytes,
            })?;
    // One compositor memfd overlaps the retained protected mappings while its
    // contents are copied. The other pending memfds are no larger than their
    // already charged mapping slots.
    let largest_frame_bytes = current.largest_frame_bytes.max(layout.byte_len());
    bytes
        .checked_add(largest_frame_bytes)
        .filter(|peak| *peak <= options.max_transaction_bytes)
        .ok_or(WlrCaptureError::TransactionTooLarge {
            limit: options.max_transaction_bytes,
        })?;
    Ok(ResourceUsage {
        bytes,
        pixels,
        largest_frame_bytes,
    })
}

impl ActiveWlrCapture {
    fn complete(&self) -> bool {
        self.frames.values().all(|frame| frame.result.is_some())
    }

    fn destroy(mut self) {
        for pending in self.frames.values_mut() {
            if let Some(frame) = pending.frame.take() {
                frame.destroy();
            }
            if let Some(backing) = pending.backing.take() {
                backing.buffer.destroy();
            }
        }
        self.manager.destroy();
    }

    fn into_transaction(mut self) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        let mut frames = Vec::with_capacity(self.frames.len());
        for pending in self.frames.values_mut() {
            let Some(frame) = pending.result.take() else {
                self.destroy();
                return Err(WlrCaptureError::Dispatch {
                    message: "capture completion barrier had a missing frame".to_owned(),
                });
            };
            frames.push(frame);
        }
        frames.sort_by_key(|frame| frame.transaction_index);
        self.manager.destroy();
        self.memory_reservation
            .try_resize(self.allocated_bytes)
            .map_err(image_memory_error)?;
        Ok(BudgetedCaptureTransaction {
            transaction: CaptureTransaction {
                backend: CaptureBackend::WlrScreencopy,
                topology_generation: self.topology_generation,
                frames,
            },
            reservation: self.memory_reservation,
        })
    }
}

impl WaylandDiscovery {
    /// Captures all currently registered outputs with one explicitly selected backend.
    ///
    /// Each backend has an independent frame path; this method never silently
    /// changes backends.
    ///
    /// # Errors
    ///
    /// Returns an error if the backend is unavailable, a frame is invalid, the
    /// topology changes, the deadline expires, or any output fails. No partial
    /// frame set is returned.
    pub fn capture_all_outputs(
        &mut self,
        backend: CaptureBackend,
        options: WlrCaptureOptions,
    ) -> Result<CaptureTransaction, WlrCaptureError> {
        let budget = ImageMemoryBudget::new(options.max_transaction_bytes);
        self.capture_all_outputs_with_budget(backend, options, &budget)
            .map(BudgetedCaptureTransaction::into_unbudgeted)
    }

    /// Captures all outputs while charging backing and returned frame bytes to
    /// one process-wide image-memory counter.
    ///
    /// # Errors
    ///
    /// Returns an all-or-nothing capture or shared-budget error.
    pub fn capture_all_outputs_with_budget(
        &mut self,
        backend: CaptureBackend,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
    ) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        let cancel = Arc::new(AtomicBool::new(false));
        self.capture_all_outputs_cancellable_with_budget(backend, options, memory_budget, &cancel)
    }

    /// Captures all outputs while allowing another thread to cancel the
    /// transaction and charging every frame allocation to one shared budget.
    ///
    /// Cancellation destroys every pending protocol object, releases its
    /// shared-memory backing, and flushes that cleanup before returning
    /// [`WlrCaptureError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns an all-or-nothing capture, cancellation, protocol, deadline,
    /// topology, or shared-budget error.
    pub fn capture_all_outputs_cancellable_with_budget(
        &mut self,
        backend: CaptureBackend,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
        cancel: &Arc<AtomicBool>,
    ) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        match backend {
            CaptureBackend::X11 | CaptureBackend::Portal => {
                Err(WlrCaptureError::BackendNotImplemented { backend })
            }
            CaptureBackend::WlrScreencopy => {
                self.capture_all_outputs_wlr_with_budget(options, memory_budget, cancel)
            }
            CaptureBackend::ExtImageCopy => {
                self.capture_all_outputs_ext_with_budget(options, memory_budget, cancel)
            }
        }
    }

    /// Captures every active output using wl_shm-backed wlr-screencopy frames.
    ///
    /// Requests are emitted back-to-back and flushed once. This call then owns
    /// dispatch of the discovery queue until every output completes or the
    /// transaction aborts.
    ///
    /// # Errors
    ///
    /// Returns an all-or-nothing [`WlrCaptureError`].
    pub fn capture_all_outputs_wlr(
        &mut self,
        options: WlrCaptureOptions,
    ) -> Result<CaptureTransaction, WlrCaptureError> {
        let budget = ImageMemoryBudget::new(options.max_transaction_bytes);
        self.capture_all_outputs_wlr_with_budget(
            options,
            &budget,
            &Arc::new(AtomicBool::new(false)),
        )
        .map(BudgetedCaptureTransaction::into_unbudgeted)
    }

    pub(crate) fn capture_all_outputs_wlr_with_budget(
        &mut self,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
        cancel: &Arc<AtomicBool>,
    ) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        let options = options.validate()?;
        if cancel.load(Ordering::Acquire) {
            return Err(WlrCaptureError::Cancelled);
        }
        let deadline = Instant::now().checked_add(options.timeout).ok_or_else(|| {
            WlrCaptureError::InvalidOptions {
                reason: "capture timeout overflows the monotonic clock".to_owned(),
            }
        })?;
        self.event_queue
            .dispatch_pending(&mut self.state)
            .map_err(|error| dispatch_error(&error))?;
        self.start_wlr_capture(options, memory_budget, Arc::clone(cancel))?;

        loop {
            if cancel.load(Ordering::Acquire) {
                self.cancel_wlr_capture()?;
                return Err(WlrCaptureError::Cancelled);
            }
            self.event_queue
                .dispatch_pending(&mut self.state)
                .map_err(|error| {
                    self.abort_wlr_capture();
                    dispatch_error(&error)
                })?;
            if cancel.load(Ordering::Acquire) {
                self.cancel_wlr_capture()?;
                return Err(WlrCaptureError::Cancelled);
            }

            let started_generation = self
                .state
                .active_wlr_capture
                .as_ref()
                .map(|capture| capture.topology_generation)
                .ok_or_else(|| WlrCaptureError::Dispatch {
                    message: "active capture transaction disappeared".to_owned(),
                })?;
            if self.state.generation != started_generation {
                let error = WlrCaptureError::TopologyChanged {
                    started_generation,
                    current_generation: self.state.generation,
                };
                self.abort_wlr_capture();
                return Err(error);
            }

            if let Some(error) = self
                .state
                .active_wlr_capture
                .as_mut()
                .and_then(|capture| capture.failure.take())
            {
                self.abort_wlr_capture();
                return Err(error);
            }
            if Instant::now() >= deadline {
                self.abort_wlr_capture();
                return Err(WlrCaptureError::Timeout {
                    timeout_ms: options.timeout.as_millis(),
                });
            }
            if self
                .state
                .active_wlr_capture
                .as_ref()
                .is_some_and(ActiveWlrCapture::complete)
            {
                let Some(capture) = self.state.active_wlr_capture.take() else {
                    return Err(WlrCaptureError::Dispatch {
                        message: "active capture disappeared at completion".to_owned(),
                    });
                };
                let result = capture.into_transaction();
                self.connection
                    .flush()
                    .map_err(|error| WlrCaptureError::Io {
                        operation: "successful capture cleanup flush",
                        message: error.to_string(),
                    })?;
                return result;
            }

            let now = Instant::now();
            let Some(remaining) = deadline.checked_duration_since(now) else {
                self.abort_wlr_capture();
                return Err(WlrCaptureError::Timeout {
                    timeout_ms: options.timeout.as_millis(),
                });
            };
            let Some(read_guard) = self.connection.prepare_read() else {
                continue;
            };
            if let Err(error) = self.connection.flush() {
                drop(read_guard);
                self.abort_wlr_capture();
                return Err(WlrCaptureError::Io {
                    operation: "connection flush",
                    message: error.to_string(),
                });
            }

            let poll_window = remaining.min(CANCELLATION_POLL_INTERVAL);
            let timeout = duration_to_timespec(poll_window);
            let poll_deadline = Instant::now()
                .checked_add(poll_window)
                .unwrap_or(deadline)
                .min(deadline);
            let mut descriptors = [PollFd::from_borrowed_fd(
                read_guard.connection_fd(),
                PollFlags::IN | PollFlags::ERR | PollFlags::HUP,
            )];
            match poll_retry(&mut descriptors, poll_deadline, &timeout) {
                Ok(0) => {
                    drop(read_guard);
                }
                Ok(_) => match read_guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => {
                        self.abort_wlr_capture();
                        return Err(WlrCaptureError::Io {
                            operation: "Wayland socket read",
                            message: error.to_string(),
                        });
                    }
                },
                Err(error) => {
                    drop(read_guard);
                    self.abort_wlr_capture();
                    return Err(WlrCaptureError::Io {
                        operation: "Wayland socket poll",
                        message: error.to_string(),
                    });
                }
            }
        }
    }

    fn start_wlr_capture(
        &mut self,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), WlrCaptureError> {
        if self.state.active_wlr_capture.is_some() || self.state.active_ext_capture.is_some() {
            return Err(WlrCaptureError::AlreadyActive);
        }
        let manager_global = self
            .state
            .globals
            .iter()
            .find(|global| global.interface == KnownProtocol::WlrScreencopy.interface_name())
            .cloned()
            .ok_or(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::WlrScreencopy.interface_name(),
            })?;
        let shm_global = self
            .state
            .globals
            .iter()
            .find(|global| global.interface == KnownProtocol::SharedMemory.interface_name())
            .cloned()
            .ok_or(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::SharedMemory.interface_name(),
            })?;
        if manager_global.advertised_version == 0 {
            return Err(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::WlrScreencopy.interface_name(),
            });
        }
        if shm_global.advertised_version == 0 {
            return Err(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::SharedMemory.interface_name(),
            });
        }

        let outputs: Vec<_> = self
            .state
            .outputs
            .iter()
            .filter_map(|(name, output)| {
                self.state
                    .output_proxies
                    .get(name)
                    .map(|proxy| (*name, output.clone(), proxy.clone()))
            })
            .collect();
        if outputs.is_empty() {
            return Err(WlrCaptureError::NoOutputs);
        }
        if outputs.len() > options.max_outputs {
            return Err(WlrCaptureError::TooManyOutputs {
                count: outputs.len(),
                limit: options.max_outputs,
            });
        }
        if outputs.len() != self.state.outputs.len() {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: "an output metadata record has no live wl_output proxy".to_owned(),
            });
        }

        let queue_handle = self.event_queue.handle();
        let registry = &self.registry;
        let shm = self
            .state
            .capture_shm
            .as_ref()
            .filter(|(registry_name, _)| *registry_name == shm_global.registry_name)
            .map(|(_, shm)| shm.clone())
            .ok_or(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::SharedMemory.interface_name(),
            })?;
        let manager_version = manager_global
            .advertised_version
            .min(zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1::interface().version);
        let manager: zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 = registry.bind(
            manager_global.registry_name,
            manager_version,
            &queue_handle,
            (),
        );

        let transaction_id = self.state.next_capture_id;
        self.state.next_capture_id = self.state.next_capture_id.wrapping_add(1).max(1);
        let mut frames = BTreeMap::new();
        for (transaction_index, (registry_name, output, proxy)) in outputs.into_iter().enumerate() {
            let key = CaptureFrameKey {
                transaction_id,
                output_registry_name: registry_name,
            };
            let frame = manager.capture_output(
                i32::from(options.overlay_cursor),
                &proxy,
                &queue_handle,
                key,
            );
            frames.insert(
                registry_name,
                PendingFrame {
                    transaction_index,
                    output,
                    frame: Some(frame),
                    layout: None,
                    backing: None,
                    source_flags: 0,
                    result: None,
                },
            );
        }
        self.state.active_wlr_capture = Some(ActiveWlrCapture {
            id: transaction_id,
            topology_generation: self.state.generation,
            options,
            manager,
            shm,
            frames,
            allocated_bytes: 0,
            allocated_pixels: 0,
            largest_frame_bytes: 0,
            memory_reservation: memory_budget.try_reserve(0).map_err(image_memory_error)?,
            cancel,
            failure: None,
        });
        if let Err(error) = self.connection.flush() {
            self.abort_wlr_capture();
            return Err(WlrCaptureError::Io {
                operation: "initial capture request flush",
                message: error.to_string(),
            });
        }
        Ok(())
    }

    fn abort_wlr_capture(&mut self) {
        if let Some(capture) = self.state.active_wlr_capture.take() {
            capture.destroy();
            let _ = self.connection.flush();
        }
    }

    fn cancel_wlr_capture(&mut self) -> Result<(), WlrCaptureError> {
        if let Some(capture) = self.state.active_wlr_capture.take() {
            capture.destroy();
            self.connection
                .flush()
                .map_err(|error| WlrCaptureError::Io {
                    operation: "cancelled capture cleanup flush",
                    message: error.to_string(),
                })?;
        }
        Ok(())
    }
}

pub(crate) fn dispatch_error(error: &wayland_client::DispatchError) -> WlrCaptureError {
    WlrCaptureError::Dispatch {
        message: error.to_string(),
    }
}

pub(crate) fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

pub(crate) fn poll_retry(
    descriptors: &mut [PollFd<'_>],
    deadline: Instant,
    initial_timeout: &Timespec,
) -> rustix::io::Result<usize> {
    let mut timeout = *initial_timeout;
    loop {
        match poll(descriptors, Some(&timeout)) {
            Err(Errno::INTR) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Ok(0);
                };
                timeout = duration_to_timespec(remaining);
            }
            result => return result,
        }
    }
}

fn begin_copy(state: &mut DiscoveryState, key: CaptureFrameKey, qh: &QueueHandle<DiscoveryState>) {
    let Some(active) = state.active_wlr_capture.as_ref() else {
        return;
    };
    if active.id != key.transaction_id || active.failure.is_some() {
        return;
    }
    if active.cancel.load(Ordering::Acquire) {
        fail_active(state, WlrCaptureError::Cancelled);
        return;
    }
    let Some(pending) = active.frames.get(&key.output_registry_name) else {
        return;
    };
    if pending.backing.is_some() || pending.result.is_some() {
        return;
    }
    let Some(layout) = pending.layout.as_ref() else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "compositor finished buffer enumeration without a wl_shm format".to_owned(),
            },
        );
        return;
    };
    let Some(frame) = pending.frame.clone() else {
        return;
    };
    let layout_public = layout.public;
    let wire_format = layout.wire_format;
    let options = active.options;
    let shm = active.shm.clone();
    let reservation = reserve_resources(
        ResourceUsage {
            bytes: active.allocated_bytes,
            pixels: active.allocated_pixels,
            largest_frame_bytes: active.largest_frame_bytes,
        },
        layout_public,
        options,
    );
    let reservation = match reservation {
        Ok(reservation) => reservation,
        Err(error) => {
            fail_active(state, error);
            return;
        }
    };
    let Some(peak_bytes) = reservation
        .bytes
        .checked_add(reservation.largest_frame_bytes)
    else {
        fail_active(
            state,
            WlrCaptureError::TransactionTooLarge {
                limit: options.max_transaction_bytes,
            },
        );
        return;
    };
    if let Err(error) = state
        .active_wlr_capture
        .as_mut()
        .expect("active capture was checked above")
        .memory_reservation
        .try_resize(peak_bytes)
        .map_err(image_memory_error)
    {
        fail_active(state, error);
        return;
    }
    match allocate_backing(&shm, layout_public, wire_format, qh) {
        Ok(backing) => {
            frame.copy(&backing.buffer);
            let Some(active) = state.active_wlr_capture.as_mut() else {
                return;
            };
            active.allocated_bytes = reservation.bytes;
            active.allocated_pixels = reservation.pixels;
            active.largest_frame_bytes = reservation.largest_frame_bytes;
            if let Some(pending) = active.frames.get_mut(&key.output_registry_name) {
                pending.backing = Some(backing);
            }
        }
        Err(mut error) => {
            attach_output(&mut error, key.output_registry_name);
            fail_active(state, error);
        }
    }
}

pub(crate) fn allocate_backing(
    shm: &wl_shm::WlShm,
    layout: CaptureFrameLayout,
    wire_format: wl_shm::Format,
    qh: &QueueHandle<DiscoveryState>,
) -> Result<SharedMemoryBacking, WlrCaptureError> {
    let fd = memfd_create(
        "cookie-cutter-wlr-frame",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(|error| WlrCaptureError::Io {
        operation: "memfd creation",
        message: error.to_string(),
    })?;
    ftruncate(&fd, layout.byte_len()).map_err(|error| WlrCaptureError::Io {
        operation: "memfd sizing",
        message: error.to_string(),
    })?;
    fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL).map_err(
        |error| WlrCaptureError::Io {
            operation: "memfd size sealing",
            message: error.to_string(),
        },
    )?;

    let pool_size =
        i32::try_from(layout.byte_len()).map_err(|_| WlrCaptureError::InvalidFrame {
            output_registry_name: None,
            reason: "frame allocation exceeds wl_shm pool limits".to_owned(),
        })?;
    let width = i32::try_from(layout.width).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: None,
        reason: "frame width exceeds wl_shm limits".to_owned(),
    })?;
    let height = i32::try_from(layout.height).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: None,
        reason: "frame height exceeds wl_shm limits".to_owned(),
    })?;
    let stride = i32::try_from(layout.stride).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: None,
        reason: "frame stride exceeds wl_shm limits".to_owned(),
    })?;

    let pool = shm.create_pool(fd.as_fd(), pool_size, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wire_format, qh, ());
    pool.destroy();
    Ok(SharedMemoryBacking { fd, buffer })
}

fn finish_frame(
    state: &mut DiscoveryState,
    key: CaptureFrameKey,
    timestamp: PresentationTimestamp,
) {
    if state.active_wlr_capture.as_ref().is_some_and(|active| {
        active.id == key.transaction_id && active.cancel.load(Ordering::Acquire)
    }) {
        fail_active(state, WlrCaptureError::Cancelled);
        return;
    }
    let Some(active) = state.active_wlr_capture.as_mut() else {
        return;
    };
    if active.id != key.transaction_id || active.failure.is_some() {
        return;
    }
    let Some(pending) = active.frames.get_mut(&key.output_registry_name) else {
        return;
    };
    let Some(layout) = pending.layout.as_ref().map(|layout| layout.public) else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ready event arrived without wl_shm metadata".to_owned(),
            },
        );
        return;
    };
    let Some(backing) = pending.backing.take() else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ready event arrived before a wl_shm buffer was copied".to_owned(),
            },
        );
        return;
    };

    let source_flags = pending.source_flags;
    let y_inverted = source_flags & 1 != 0;
    let (Ok(byte_len), Ok(stride), Ok(height)) = (
        usize::try_from(layout.byte_len()),
        usize::try_from(layout.stride),
        usize::try_from(layout.height),
    ) else {
        backing.buffer.destroy();
        if let Some(frame) = pending.frame.take() {
            frame.destroy();
        }
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "validated frame layout does not fit this platform's address space"
                    .to_owned(),
            },
        );
        return;
    };
    let mut bytes = CaptureBytes::zeroed(byte_len);
    let read_result = pread_exact(&backing.fd, &mut bytes);
    backing.buffer.destroy();
    if let Some(frame) = pending.frame.take() {
        frame.destroy();
    }
    if let Err(error) = read_result {
        fail_active(
            state,
            WlrCaptureError::Io {
                operation: "captured memfd read",
                message: error.to_string(),
            },
        );
        return;
    }
    let bytes = normalize_rows(bytes, stride, height, y_inverted);
    pending.result = Some(CaptureFrame {
        transaction_index: pending.transaction_index,
        output: pending.output.clone(),
        layout,
        buffer_transform: wlr_buffer_transform(&pending.output),
        source_y_inverted: y_inverted,
        source_flags,
        presentation_timestamp: timestamp,
        damage: Vec::new(),
        bytes,
    });
}

fn wlr_buffer_transform(output: &OutputInfo) -> OutputTransform {
    // wlr-screencopy has no per-frame transform event. Its buffer uses the
    // output's transform captured before the transaction was submitted.
    output.transform
}

pub(crate) fn pread_exact(fd: &OwnedFd, mut bytes: &mut [u8]) -> rustix::io::Result<()> {
    let mut offset = 0_u64;
    while !bytes.is_empty() {
        match pread(fd, &mut *bytes, offset) {
            Ok(0) => return Err(Errno::IO),
            Ok(count) => {
                offset = offset
                    .checked_add(u64::try_from(count).map_err(|_| Errno::OVERFLOW)?)
                    .ok_or(Errno::OVERFLOW)?;
                bytes = &mut bytes[count..];
            }
            Err(Errno::INTR) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn fail_active(state: &mut DiscoveryState, error: WlrCaptureError) {
    if let Some(active) = state.active_wlr_capture.as_mut()
        && active.failure.is_none()
    {
        active.failure = Some(error);
    }
}

fn attach_output(error: &mut WlrCaptureError, output_registry_name: u32) {
    if let WlrCaptureError::InvalidFrame {
        output_registry_name: output,
        ..
    } = error
    {
        *output = Some(output_registry_name);
    }
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "the function is passed directly to Result::map_err"
)]
pub(crate) fn image_memory_error(error: MemoryError) -> WlrCaptureError {
    match error {
        MemoryError::ResourceLimit {
            required, limit, ..
        } => WlrCaptureError::ImageMemoryBudgetExceeded { required, limit },
        MemoryError::InvalidCommand(_) => WlrCaptureError::ImageMemoryBudgetExceeded {
            required: u64::MAX,
            limit: u64::MAX - 1,
        },
    }
}

impl Dispatch<wl_shm::WlShm, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_shm::WlShm,
        _event: wl_shm::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_shm_pool::WlShmPool,
        _event: wl_shm_pool::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_buffer::WlBuffer,
        _event: wl_buffer::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _proxy: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        _event: zwlr_screencopy_manager_v1::Event,
        _data: &(),
        _connection: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, CaptureFrameKey> for DiscoveryState {
    fn event(
        state: &mut Self,
        proxy: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        key: &CaptureFrameKey,
        _connection: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let key = *key;
        let Some(options) = state
            .active_wlr_capture
            .as_ref()
            .filter(|active| active.id == key.transaction_id)
            .map(|active| active.options)
        else {
            return;
        };
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let WEnum::Value(wire_format) = format else {
                    fail_active(
                        state,
                        WlrCaptureError::InvalidFrame {
                            output_registry_name: Some(key.output_registry_name),
                            reason: "compositor offered an unknown wl_shm format".to_owned(),
                        },
                    );
                    return;
                };
                let public_format = map_shm_format(wire_format);
                match CaptureFrameLayout::checked(width, height, stride, public_format, options) {
                    Ok(layout) => {
                        if let Some(pending) = state
                            .active_wlr_capture
                            .as_mut()
                            .filter(|active| active.id == key.transaction_id)
                            .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                        {
                            if pending.layout.is_some() {
                                fail_active(
                                    state,
                                    WlrCaptureError::InvalidFrame {
                                        output_registry_name: Some(key.output_registry_name),
                                        reason: "compositor sent duplicate wl_shm metadata"
                                            .to_owned(),
                                    },
                                );
                                return;
                            }
                            pending.layout = Some(PendingLayout {
                                public: layout,
                                wire_format,
                            });
                        }
                        if proxy.version() < 3 {
                            begin_copy(state, key, qh);
                        }
                    }
                    Err(mut error) => {
                        attach_output(&mut error, key.output_registry_name);
                        fail_active(state, error);
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => begin_copy(state, key, qh),
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                let raw = match flags {
                    WEnum::Value(flags) => flags.bits(),
                    WEnum::Unknown(raw) => raw,
                };
                if let Some(pending) = state
                    .active_wlr_capture
                    .as_mut()
                    .filter(|active| active.id == key.transaction_id)
                    .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                {
                    pending.source_flags = raw;
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => match PresentationTimestamp::checked(tv_sec_hi, tv_sec_lo, tv_nsec) {
                Ok(timestamp) => finish_frame(state, key, timestamp),
                Err(mut error) => {
                    attach_output(&mut error, key.output_registry_name);
                    fail_active(state, error);
                }
            },
            zwlr_screencopy_frame_v1::Event::Failed => {
                if let Some(active) = state
                    .active_wlr_capture
                    .as_mut()
                    .filter(|active| active.id == key.transaction_id)
                    && let Some(pending) = active.frames.get_mut(&key.output_registry_name)
                {
                    if let Some(frame) = pending.frame.take() {
                        frame.destroy();
                    }
                    if let Some(backing) = pending.backing.take() {
                        backing.buffer.destroy();
                    }
                }
                fail_active(
                    state,
                    WlrCaptureError::FrameFailed {
                        output_registry_name: key.output_registry_name,
                    },
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_layout_limits_and_checked_size() {
        let options = WlrCaptureOptions {
            max_dimension: 100,
            max_frame_bytes: 1_000,
            max_transaction_bytes: 2_000,
            ..WlrCaptureOptions::default()
        };
        let layout = CaptureFrameLayout::checked(10, 20, 40, ShmPixelFormat::Xrgb8888, options)
            .expect("valid layout");
        assert_eq!(layout.byte_len(), 800);
        assert!(
            CaptureFrameLayout::checked(101, 20, 40, ShmPixelFormat::Xrgb8888, options).is_err()
        );
        assert!(
            CaptureFrameLayout::checked(10, 30, 40, ShmPixelFormat::Xrgb8888, options).is_err()
        );
        assert!(
            CaptureFrameLayout::checked(10, 20, 39, ShmPixelFormat::Xrgb8888, options).is_err()
        );
        assert!(
            CaptureFrameLayout::checked(10, 20, 40, ShmPixelFormat::Other(42), options).is_err()
        );
    }

    #[test]
    fn normalizes_y_inverted_rows_once() {
        let source = vec![7, 8, 9, 10, 3, 4, 5, 6, 0, 1, 2, 3];
        assert_eq!(
            &*normalize_rows(source.clone().into(), 4, 3, true),
            &[0, 1, 2, 3, 3, 4, 5, 6, 7, 8, 9, 10]
        );
        assert_eq!(&*normalize_rows(source.clone().into(), 4, 3, false), source);
    }

    #[test]
    fn readback_mapping_moves_once_and_keeps_its_page_charge() {
        let mut bytes = CaptureBytes::zeroed(8);
        bytes.copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(bytes.capacity(), 65_536);
        assert!(bytes.dump_excluded());
        let original = bytes.as_ptr();
        let builder = bytes.take_builder().unwrap();
        assert_eq!(builder.as_ref().as_ptr(), original);
        assert_eq!(bytes.capacity(), 0);
        assert!(bytes.take_builder().is_none());
        assert_eq!(
            builder.finish().unwrap().as_ref(),
            &[1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn release_wipe_overwrites_the_complete_initialized_capture_payload() {
        let mut bytes = CaptureBytes::from_vec(vec![1, 2, 3, 4, 5, 6, 7, 8]);
        best_effort_wipe(bytes.as_mut_slice());
        assert_eq!(&*bytes, &[0; 8]);
    }

    #[test]
    fn capture_heap_fallback_is_wiped_but_cannot_report_dump_exclusion() {
        let mut bytes = CaptureBytes {
            storage: CaptureByteStorage::Heap(vec![9, 8, 7, 6]),
        };
        assert!(!bytes.dump_excluded());
        best_effort_wipe(bytes.as_mut_slice());
        assert_eq!(&*bytes, &[0; 4]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn owned_capture_bytes_use_a_dontdump_mapping_on_linux() {
        let bytes = CaptureBytes::from_vec(vec![1, 2, 3, 4]);
        assert!(bytes.dump_excluded());
        assert_eq!(&*bytes, &[1, 2, 3, 4]);
        assert_eq!(bytes.capacity(), 65_536);
    }

    #[test]
    fn capture_byte_debug_output_never_contains_payload_contents() {
        let bytes = CaptureBytes::from_vec(vec![17, 93, 201, 44, 178, 61]);
        let debug = format!("{bytes:?}");
        assert!(debug.contains("length"));
        assert!(!debug.contains("[17, 93, 201, 44, 178, 61]"));
    }

    #[test]
    fn normal_capture_error_formatting_omits_dynamic_details() {
        const SECRET: &str = "PRIVATE_ANNOTATION_OR_PIXEL_TEXT_918273";
        let errors = [
            WlrCaptureError::InvalidOptions {
                reason: SECRET.to_owned(),
            },
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(7),
                reason: SECRET.to_owned(),
            },
            WlrCaptureError::Io {
                operation: "captured memfd read",
                message: SECRET.to_owned(),
            },
            WlrCaptureError::Dispatch {
                message: SECRET.to_owned(),
            },
        ];

        let formatted = errors
            .iter()
            .flat_map(|error| [format!("{error}"), format!("{error:?}")])
            .collect::<Vec<_>>()
            .join("\n");

        assert!(formatted.len() < 1_024);
        assert!(formatted.contains("capture options are invalid"));
        assert!(formatted.contains("invalid capture frame for output 7"));
        assert!(formatted.contains("captured memfd read"));
        assert!(!formatted.contains(SECRET));
    }

    #[test]
    fn combines_timestamp_halves_and_rejects_bad_nanoseconds() {
        let timestamp = PresentationTimestamp::checked(1, 2, 3).expect("valid timestamp");
        assert_eq!(timestamp.seconds, (1_u64 << 32) | 2);
        assert_eq!(timestamp.nanoseconds, 3);
        assert!(PresentationTimestamp::checked(0, 0, 1_000_000_000).is_err());
    }

    #[test]
    fn wlr_buffer_transform_uses_the_snapshotted_output_transform() {
        let mut output = OutputInfo::new(7, 4);
        output.transform = OutputTransform::Rotate270;
        assert_eq!(wlr_buffer_transform(&output), OutputTransform::Rotate270);
    }

    #[test]
    fn pixel_format_codes_match_wayland_and_drm_values() {
        assert_eq!(ShmPixelFormat::Argb8888.code(), 0);
        assert_eq!(ShmPixelFormat::Xrgb8888.code(), 1);
        assert_eq!(ShmPixelFormat::Abgr8888.code(), 0x3432_4241);
        assert_eq!(ShmPixelFormat::Bgrx8888.code(), 0x3432_5842);
    }

    #[test]
    fn computes_multi_output_presentation_skew() {
        let layout = CaptureFrameLayout {
            width: 1,
            height: 1,
            stride: 4,
            format: ShmPixelFormat::Xrgb8888,
        };
        let frame = |index, seconds, nanoseconds| CaptureFrame {
            transaction_index: index,
            output: OutputInfo::new(u32::try_from(index).expect("small test index"), 4),
            layout,
            buffer_transform: OutputTransform::Normal,
            source_y_inverted: false,
            source_flags: 0,
            presentation_timestamp: PresentationTimestamp {
                seconds,
                nanoseconds,
            },
            damage: Vec::new(),
            bytes: vec![0; 4].into(),
        };
        let transaction = CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 4,
            frames: vec![frame(0, 10, 900_000_000), frame(1, 12, 100_000_000)],
        };
        assert_eq!(
            transaction.presentation_skew(),
            Duration::from_millis(1_200)
        );
    }

    #[test]
    fn safely_reads_anonymous_memfd_at_fixed_offsets() {
        let fd = memfd_create("cookie-cutter-capture-test", MemfdFlags::CLOEXEC)
            .expect("create test memfd");
        ftruncate(&fd, 8).expect("size test memfd");
        assert_eq!(
            rustix::io::pwrite(&fd, &[1, 2, 3, 4, 5, 6, 7, 8], 0).expect("write test memfd"),
            8
        );
        let mut bytes = [0_u8; 8];
        pread_exact(&fd, &mut bytes).expect("read test memfd");
        assert_eq!(bytes, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn accounts_for_memfd_to_owned_bytes_peak_and_total_pixels() {
        let layout = CaptureFrameLayout {
            width: 10,
            height: 10,
            stride: 40,
            format: ShmPixelFormat::Argb8888,
        };
        let options = WlrCaptureOptions {
            max_total_pixels: 250,
            max_frame_bytes: 1_000,
            max_transaction_bytes: 140_000,
            ..WlrCaptureOptions::default()
        };
        let empty = ResourceUsage {
            bytes: 0,
            pixels: 0,
            largest_frame_bytes: 0,
        };
        let one = reserve_resources(empty, layout, options).expect("first frame fits");
        assert_eq!(one.bytes, 65_536);
        assert_eq!(one.pixels, 100);
        let two = reserve_resources(one, layout, options).expect("two frames and copy peak fit");
        assert_eq!(two.bytes, 131_072);
        assert!(matches!(
            reserve_resources(two, layout, options),
            Err(WlrCaptureError::TransactionTooManyPixels { limit: 250 })
        ));

        let memory_limited = WlrCaptureOptions {
            max_total_pixels: 1_000,
            max_transaction_bytes: 131_400,
            ..options
        };
        assert!(matches!(
            reserve_resources(two, layout, memory_limited),
            Err(WlrCaptureError::TransactionTooLarge { limit: 131_400 })
        ));
    }
}
