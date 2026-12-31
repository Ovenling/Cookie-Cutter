//! Thread-owned layer-shell editor session.
//!
//! The editor takes exclusive ownership of normalized captured pixels while its session event loop
//! is active. Successful finalization moves those pixels and the retained document back to the
//! daemon without cloning image data.

mod controller;
mod scene_sync;
mod ui_process;
pub use ui_process::EditorPreload;
mod paint;
mod runtime;
mod shortcuts;
mod toolbar;

pub(super) const USE_UI_TOOLBAR: bool = true;
pub(super) const USE_UI_CANVAS: bool = true;

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cookie_cutter_core::{EditorDocument, EventNotifier, ImageMemoryBudget, config::Config};
use cookie_cutter_wayland::CoreClipboardRequest;
use thiserror::Error;

use crate::{PreparedCapture, finalize::FinalizedExport};

/// Normal, non-exporting ways an editor session can end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorCancelReason {
    Escape,
    Command,
    ControllerDropped,
}

/// Terminal action requested through the shared canonical export graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorFinalizeAction {
    Copy,
    Save,
    Pin,
    SendToPantry,
    SaveRegions,
    PinRegions,
    SendRegionsToPantry,
}

impl EditorFinalizeAction {
    #[must_use]
    pub const fn separate_regions(self) -> bool {
        matches!(
            self,
            Self::SaveRegions | Self::PinRegions | Self::SendRegionsToPantry
        )
    }

    #[must_use]
    pub const fn combined_action(self) -> Self {
        match self {
            Self::SaveRegions => Self::Save,
            Self::PinRegions => Self::Pin,
            Self::SendRegionsToPantry => Self::SendToPantry,
            action => action,
        }
    }
}

/// Terminal result of a successfully managed editor session.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "successful zero-copy finalization intentionally returns both thread-owned session values"
)]
pub enum EditorOutcome {
    Cancelled {
        reason: EditorCancelReason,
    },
    Finalize {
        capture: PreparedCapture,
        document: EditorDocument,
    },
}

/// Lifecycle notifications that do not transfer session ownership.
#[derive(Debug, Clone)]
pub enum EditorEvent {
    /// Every output reached the active renderer's first-frame readiness barrier.
    /// egui reports after paint; the native path waits for surface callbacks.
    Mapped {
        output_count: usize,
        topology_generation: u64,
    },
    /// Enter was pressed without a capture region and the instruction was redrawn.
    NoRegionInstructionShown,
    /// The editor remains mapped until the controller acknowledges this exact request.
    FinalizeRequested {
        request_id: u64,
        action: EditorFinalizeAction,
        save_path: Option<PathBuf>,
        exports: Vec<Arc<FinalizedExport>>,
    },
    /// A recoverable local export or externally reported action failure was shown in the editor.
    FinalizationFailed { reason: String },
}

#[derive(Debug, Clone)]
struct EditorEventSender {
    sender: mpsc::Sender<EditorEvent>,
    owner_wake: EventNotifier,
}

struct EditorCompletionWake {
    published: Arc<AtomicBool>,
    owner_wake: EventNotifier,
}

impl Drop for EditorCompletionWake {
    fn drop(&mut self) {
        self.published.store(true, Ordering::Release);
        self.owner_wake.notify();
    }
}

impl EditorEventSender {
    fn send(&self, event: EditorEvent) -> Result<(), mpsc::SendError<EditorEvent>> {
        self.sender.send(event).inspect(|()| {
            self.owner_wake.notify();
        })
    }
}

/// Typed editor setup, protocol, presentation, input, and teardown failures.
#[derive(Debug, Error)]
pub enum EditorRuntimeError {
    #[error("invalid editor configuration: {0}")]
    Config(#[from] cookie_cutter_core::CoreError),
    #[error("could not connect to the Wayland compositor: {0}")]
    Connect(String),
    #[error("could not initialize the Wayland registry: {0}")]
    Registry(String),
    #[error("required Wayland global {protocol} is unavailable: {reason}")]
    MissingGlobal {
        protocol: &'static str,
        reason: String,
    },
    #[error("captured output set does not match the active compositor outputs: {reason}")]
    OutputSetMismatch { reason: String },
    #[error("no Wayland seat with both pointer and keyboard capabilities is available")]
    MissingInputSeat,
    #[error("could not bind {capability} input: {reason}")]
    InputBinding {
        capability: &'static str,
        reason: String,
    },
    #[error("output topology changed while editing: {reason}")]
    TopologyChanged { reason: String },
    #[error("editor surface for {output} was closed by the compositor")]
    SurfaceClosed { output: String },
    #[error(
        "editor surface for {output} configured as {actual_width}x{actual_height}; expected {expected_width}x{expected_height}"
    )]
    ConfigureSizeMismatch {
        output: String,
        expected_width: u32,
        expected_height: u32,
        actual_width: u32,
        actual_height: u32,
    },
    #[error("editor mapping did not complete within {timeout_ms} ms")]
    MappingTimeout { timeout_ms: u64 },
    #[error("could not present editor surface for {output}: {reason}")]
    Presentation { output: String, reason: String },
    #[error("Wayland {operation} failed: {reason}")]
    Wayland {
        operation: &'static str,
        reason: String,
    },
    #[error("editor interaction failed: {0}")]
    Interaction(cookie_cutter_core::CoreError),
    #[error("editor finalization {stage} failed: {reason}")]
    Finalization { stage: &'static str, reason: String },
    #[error("received an acknowledgment for stale finalization request {request_id}")]
    UnexpectedFinalizationAck { request_id: u64 },
    #[error(
        "received an acknowledgment for finalization request {request_id}, but request {expected_request_id} is pending"
    )]
    MismatchedFinalizationAck {
        request_id: u64,
        expected_request_id: u64,
    },
    #[error("editor controller disconnected")]
    ControllerDisconnected,
    #[error("editor runtime thread panicked")]
    ThreadPanicked,
}

impl From<cookie_cutter_core::MemoryError> for EditorRuntimeError {
    fn from(error: cookie_cutter_core::MemoryError) -> Self {
        Self::Interaction(error.into())
    }
}

/// Failure to create the editor runtime thread.
#[derive(Debug, Error)]
#[error("could not spawn the editor runtime thread: {0}")]
pub struct EditorStartError(#[from] io::Error);

/// Failure to enqueue a controller command.
#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
pub enum EditorCommandError {
    #[error("the editor command queue is busy; retry the command")]
    Busy,
    #[error("the editor command queue is unavailable")]
    Disconnected,
}

#[derive(Debug)]
pub(super) enum EditorCommand {
    Cancel,
    ClaimCoreClipboard {
        request_id: u64,
        request: CoreClipboardRequest,
    },
    FinalizeSucceeded {
        request_id: u64,
    },
    FinalizeFailed {
        request_id: u64,
        reason: String,
    },
}

const FINALIZATION_LEASE_AVAILABLE: u64 = 0;
const FINALIZATION_LEASE_CLAIMED_TAG: u64 = 1 << 62;
const FINALIZATION_LEASE_COMMITTED_TAG: u64 = 1 << 63;
const FINALIZATION_LEASE_TAG_MASK: u64 = 3 << 62;
const FINALIZATION_LEASE_COMMITTED_CANCELLED_TAG: u64 = FINALIZATION_LEASE_TAG_MASK;
const FINALIZATION_LEASE_TERMINAL: u64 = FINALIZATION_LEASE_COMMITTED_CANCELLED_TAG;
pub(super) const MAX_FINALIZATION_REQUEST_ID: u64 = (1 << 62) - 1;

/// One correlated, single-consumer handoff from the editor runtime to its owner.
///
/// Zero is the reusable unpublished state. The top two bits encode claimed, committed, and
/// committed-then-cancelled states while retaining the request identifier; a cancellation tag
/// with a zero identifier is terminal cancellation. This lets destination completion, recoverable
/// publication failure, and local cancellation compete in one atomic modification order.
#[derive(Debug, Default)]
pub(super) struct FinalizationLease {
    request_id: AtomicU64,
    publication_gate: Mutex<()>,
}

impl FinalizationLease {
    fn lock_publication(&self) -> MutexGuard<'_, ()> {
        self.publication_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn publish(&self, request_id: u64) -> bool {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return false;
        }
        self.request_id
            .compare_exchange(
                FINALIZATION_LEASE_AVAILABLE,
                request_id,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn publish_event_if_active<E>(
        &self,
        request_id: u64,
        cancel_requested: &AtomicBool,
        publish_event: impl FnOnce() -> Result<(), E>,
    ) -> Result<FinalizationPublication, E> {
        let _guard = self.lock_publication();
        if cancel_requested.load(Ordering::Acquire) {
            return Ok(FinalizationPublication::Cancelled);
        }
        if !self.publish(request_id) {
            return Ok(FinalizationPublication::LeaseUnavailable);
        }
        if let Err(error) = publish_event() {
            self.invalidate();
            return Err(error);
        }
        Ok(FinalizationPublication::Published)
    }

    fn try_claim(&self, request_id: u64) -> bool {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return false;
        }
        self.request_id
            .compare_exchange(
                request_id,
                claimed_finalization_state(request_id),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn is_offered(&self, request_id: u64) -> bool {
        request_id != FINALIZATION_LEASE_AVAILABLE
            && request_id <= MAX_FINALIZATION_REQUEST_ID
            && self.request_id.load(Ordering::Acquire) == request_id
    }

    fn try_commit(&self, request_id: u64) -> bool {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return false;
        }
        self.request_id
            .compare_exchange(
                claimed_finalization_state(request_id),
                committed_finalization_state(request_id),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn continue_batch(&self, request_id: u64) -> bool {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return false;
        }
        match self.request_id.compare_exchange(
            committed_finalization_state(request_id),
            claimed_finalization_state(request_id),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => true,
            Err(state) => {
                if state == committed_cancelled_finalization_state(request_id) {
                    let _ = self.request_id.compare_exchange(
                        state,
                        FINALIZATION_LEASE_TERMINAL,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                false
            }
        }
    }

    fn rollback_commit(&self, request_id: u64) -> FinalizationRollbackOutcome {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return FinalizationRollbackOutcome::Rejected;
        }
        let committed = committed_finalization_state(request_id);
        let committed_cancelled = committed_cancelled_finalization_state(request_id);
        loop {
            let current = self.request_id.load(Ordering::Acquire);
            let (next, outcome) = if current == committed {
                (
                    FINALIZATION_LEASE_AVAILABLE,
                    FinalizationRollbackOutcome::RetryAvailable,
                )
            } else if current == committed_cancelled {
                (
                    FINALIZATION_LEASE_TERMINAL,
                    FinalizationRollbackOutcome::CancellationWon,
                )
            } else {
                return FinalizationRollbackOutcome::Rejected;
            };
            if self
                .request_id
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return outcome;
            }
        }
    }

    fn invalidate(&self) {
        self.request_id
            .store(FINALIZATION_LEASE_TERMINAL, Ordering::Release);
    }

    fn release_failed_request(&self, request_id: u64) {
        if request_id == FINALIZATION_LEASE_AVAILABLE || request_id > MAX_FINALIZATION_REQUEST_ID {
            return;
        }
        let claimed = claimed_finalization_state(request_id);
        loop {
            let current = self.request_id.load(Ordering::Acquire);
            if current != request_id && current != claimed {
                return;
            }
            if self
                .request_id
                .compare_exchange_weak(
                    current,
                    FINALIZATION_LEASE_AVAILABLE,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return;
            }
        }
    }

    fn resolve_cancellation(&self) -> CancellationResolution {
        loop {
            let current = self.request_id.load(Ordering::Acquire);
            if is_committed_finalization_state(current) {
                if self
                    .request_id
                    .compare_exchange_weak(
                        current,
                        committed_cancelled_finalization_state(finalization_request_id_from_state(
                            current,
                        )),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return CancellationResolution::FinalizationCommitted;
                }
                continue;
            }
            if is_committed_cancelled_finalization_state(current) {
                return CancellationResolution::FinalizationCommitted;
            }
            if current == FINALIZATION_LEASE_TERMINAL {
                return CancellationResolution::CancellationWon;
            }
            if self
                .request_id
                .compare_exchange_weak(
                    current,
                    FINALIZATION_LEASE_TERMINAL,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return CancellationResolution::CancellationWon;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinalizationPublication {
    Published,
    Cancelled,
    LeaseUnavailable,
}

const fn claimed_finalization_state(request_id: u64) -> u64 {
    FINALIZATION_LEASE_CLAIMED_TAG | request_id
}

const fn committed_finalization_state(request_id: u64) -> u64 {
    FINALIZATION_LEASE_COMMITTED_TAG | request_id
}

const fn committed_cancelled_finalization_state(request_id: u64) -> u64 {
    FINALIZATION_LEASE_COMMITTED_CANCELLED_TAG | request_id
}

const fn finalization_request_id_from_state(state: u64) -> u64 {
    state & !FINALIZATION_LEASE_TAG_MASK
}

const fn is_committed_finalization_state(state: u64) -> bool {
    state & FINALIZATION_LEASE_TAG_MASK == FINALIZATION_LEASE_COMMITTED_TAG
}

const fn is_committed_cancelled_finalization_state(state: u64) -> bool {
    state != FINALIZATION_LEASE_TERMINAL
        && state & FINALIZATION_LEASE_TAG_MASK == FINALIZATION_LEASE_COMMITTED_CANCELLED_TAG
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CancellationResolution {
    CancellationWon,
    FinalizationCommitted,
}

/// Result of rolling back a committed finalization after destination publication failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizationRollbackOutcome {
    /// The exact committed request returned to the reusable state and may report a retryable
    /// failure to the editor.
    RetryAvailable,
    /// Cancellation raced after the commit and must be honored instead of reviving the editor.
    CancellationWon,
    /// The identifier was invalid, stale, mismatched, unclaimed, or no longer committed.
    Rejected,
}

/// Main-thread controller for one editor runtime.
#[derive(Debug)]
pub struct EditorHandle {
    commands: SyncSender<EditorCommand>,
    runtime_wake: EventNotifier,
    cancel_requested: Arc<AtomicBool>,
    finalization_lease: Arc<FinalizationLease>,
    unmap_confirmed: Arc<AtomicBool>,
    completion_published: Arc<AtomicBool>,
    events: Receiver<EditorEvent>,
    thread: Option<JoinHandle<Result<EditorOutcome, EditorRuntimeError>>>,
}

impl EditorHandle {
    /// Requests prompt fail-closed cancellation without waiting for teardown.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError::Disconnected`] if the runtime has already finished.
    pub fn cancel(&self) -> Result<(), EditorCommandError> {
        // Serialize the cancellation linearization point with finalization
        // event publication. The critical section contains only atomics and an
        // unbounded local channel send, so it never waits for export work.
        let publication_guard = self.finalization_lease.lock_publication();
        self.cancel_requested.store(true, Ordering::Release);
        self.finalization_lease.resolve_cancellation();
        drop(publication_guard);
        if self.is_finished() {
            return Err(EditorCommandError::Disconnected);
        }
        let _ = self.commands.try_send(EditorCommand::Cancel);
        self.runtime_wake.notify();
        Ok(())
    }

    /// Claims this exact finalization request if the editor still offers it.
    ///
    /// This lock-free lease closes the gap between receiving a queued [`EditorEvent`] and acting
    /// on it: an editor that already canceled or failed invalidates the request before reaching its
    /// terminal state. A mismatched, stale, zero, or previously claimed identifier returns `false`
    /// without disturbing a different live request.
    #[must_use]
    pub fn try_claim_finalization(&self, request_id: u64) -> bool {
        self.finalization_lease.try_claim(request_id)
    }

    /// Atomically commits destination completion for this exact claimed request.
    ///
    /// Returns `true` exactly once when this request is still claimed and local cancellation has
    /// not won the race. A stale, mismatched, unclaimed, already committed, or terminally canceled
    /// request returns `false` without changing the lease. Once this succeeds, a later local
    /// cancellation cannot revoke the completed destination; the runtime waits for the success
    /// acknowledgment and finalizes normally.
    #[must_use]
    pub fn try_commit_finalization(&self, request_id: u64) -> bool {
        self.finalization_lease.try_commit(request_id)
    }

    /// Rolls this exact committed request back after destination publication failed.
    ///
    /// A matching commit returns [`FinalizationRollbackOutcome::RetryAvailable`] and makes the
    /// lease reusable so the runtime can accept a correlated failure acknowledgment. If local
    /// cancellation raced after the commit, it returns
    /// [`FinalizationRollbackOutcome::CancellationWon`] and permanently cancels the lease.
    /// Invalid, stale, mismatched, or non-committed requests return
    /// [`FinalizationRollbackOutcome::Rejected`] without changing another request.
    #[must_use]
    pub fn rollback_committed_finalization(&self, request_id: u64) -> FinalizationRollbackOutcome {
        self.finalization_lease.rollback_commit(request_id)
    }

    /// Reclaims the same request for another batch item unless cancellation won.
    pub fn continue_batch_finalization(&self, request_id: u64) -> bool {
        self.finalization_lease.continue_batch(request_id)
    }

    /// Acknowledges that the requested external action succeeded and permits teardown.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError`] if the bounded command queue is busy or disconnected.
    pub fn finalize_succeeded(&self, request_id: u64) -> Result<(), EditorCommandError> {
        self.send_command(EditorCommand::FinalizeSucceeded { request_id })
    }

    /// Activates a prepared core clipboard request using the input serial
    /// retained by this exact Copy finalization.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError`] if the bounded command queue is busy or
    /// disconnected.
    pub fn claim_core_clipboard(
        &self,
        request_id: u64,
        request: CoreClipboardRequest,
    ) -> Result<(), EditorCommandError> {
        self.send_command(EditorCommand::ClaimCoreClipboard {
            request_id,
            request,
        })
    }

    /// Reports a recoverable external action failure; the editor remains open for retry.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError`] if the bounded command queue is busy or disconnected.
    pub fn finalize_failed(
        &self,
        request_id: u64,
        reason: impl Into<String>,
    ) -> Result<(), EditorCommandError> {
        self.send_command(EditorCommand::FinalizeFailed {
            request_id,
            reason: reason.into(),
        })
    }

    /// Receives the next lifecycle notification without blocking.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError::Disconnected`] after the runtime closes its event channel.
    pub fn try_event(&self) -> Result<Option<EditorEvent>, EditorCommandError> {
        loop {
            match self.events.try_recv() {
                Ok(event) if self.event_is_live(&event) => return Ok(Some(event)),
                Ok(_) => {}
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => {
                    return Err(EditorCommandError::Disconnected);
                }
            }
        }
    }

    /// Waits for one lifecycle notification for at most `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`EditorCommandError::Disconnected`] after the runtime closes its event channel.
    pub fn recv_event_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<EditorEvent>, EditorCommandError> {
        let started = Instant::now();
        let mut remaining = timeout;
        loop {
            match self.events.recv_timeout(remaining) {
                Ok(event) if self.event_is_live(&event) => return Ok(Some(event)),
                Ok(_) => remaining = timeout.saturating_sub(started.elapsed()),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(EditorCommandError::Disconnected);
                }
            }
        }
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.completion_published.load(Ordering::Acquire)
            || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Returns whether the editor has released input, null-attached every live
    /// surface, and successfully flushed those unmap commits.
    #[must_use]
    pub fn is_unmap_confirmed(&self) -> bool {
        self.unmap_confirmed.load(Ordering::Acquire)
    }

    /// Joins a completed editor without blocking, moving final pixels and document to the caller.
    pub fn try_finish(&mut self) -> Option<Result<EditorOutcome, EditorRuntimeError>> {
        if !self.is_finished() {
            return None;
        }
        Some(join_editor(self.thread.take()))
    }

    /// Waits for teardown and moves the terminal result to the caller.
    ///
    /// # Errors
    ///
    /// Returns a typed runtime error if setup, interaction, presentation, or cleanup failed.
    pub fn finish(&mut self) -> Result<EditorOutcome, EditorRuntimeError> {
        join_editor(self.thread.take())
    }

    fn send_command(&self, command: EditorCommand) -> Result<(), EditorCommandError> {
        match self.commands.try_send(command) {
            Ok(()) => {
                self.runtime_wake.notify();
                Ok(())
            }
            Err(TrySendError::Full(_)) => Err(EditorCommandError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(EditorCommandError::Disconnected),
        }
    }

    fn event_is_live(&self, event: &EditorEvent) -> bool {
        match event {
            EditorEvent::FinalizeRequested { request_id, .. } => {
                !self.cancel_requested.load(Ordering::Acquire)
                    && self.finalization_lease.is_offered(*request_id)
            }
            _ => true,
        }
    }
}

impl Drop for EditorHandle {
    fn drop(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            let publication_guard = self.finalization_lease.lock_publication();
            self.cancel_requested.store(true, Ordering::Release);
            self.finalization_lease.resolve_cancellation();
            drop(publication_guard);
            let _ = self.commands.try_send(EditorCommand::Cancel);
            self.runtime_wake.notify();
        } else {
            self.finalization_lease.invalidate();
        }
    }
}

/// Starts an isolated editor event loop. No captured image bytes are cloned.
///
/// # Errors
///
/// Returns [`EditorStartError`] if the editor thread cannot be created.
pub fn spawn_editor(
    capture: PreparedCapture,
    config: Config,
) -> Result<EditorHandle, EditorStartError> {
    let memory_budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
    spawn_editor_budgeted(capture, config, memory_budget)
}

/// Starts an editor whose captured pixels, presentation buffers, compose
/// scratch, and final export share one process-wide image-memory budget.
///
/// # Errors
///
/// Returns [`EditorStartError`] if the editor thread cannot be created.
pub fn spawn_editor_budgeted(
    capture: PreparedCapture,
    config: Config,
    memory_budget: ImageMemoryBudget,
) -> Result<EditorHandle, EditorStartError> {
    spawn_editor_budgeted_with_notifier(capture, config, memory_budget, EventNotifier::default())
}

/// Starts a budgeted editor and wakes `owner_wake` after publishing an event
/// or reaching a terminal thread result.
///
/// # Errors
///
/// Returns [`EditorStartError`] if the editor thread cannot be created.
pub fn spawn_editor_budgeted_with_notifier(
    capture: PreparedCapture,
    config: Config,
    memory_budget: ImageMemoryBudget,
    owner_wake: EventNotifier,
) -> Result<EditorHandle, EditorStartError> {
    spawn_editor_preloaded(capture, config, memory_budget, owner_wake, None)
}

/// Starts the editor using an optional helper initialized alongside capture.
///
/// # Errors
/// Returns an error if the editor thread cannot be created.
pub fn spawn_editor_preloaded(
    capture: PreparedCapture,
    config: Config,
    memory_budget: ImageMemoryBudget,
    owner_wake: EventNotifier,
    preload: Option<EditorPreload>,
) -> Result<EditorHandle, EditorStartError> {
    let wake = crate::owner_wake::OwnerWake::new()?;
    let runtime_wake = wake.notifier();
    let (command_sender, command_receiver) = mpsc::sync_channel(4);
    let (event_sender, event_receiver) = mpsc::channel();
    let event_sender = EditorEventSender {
        sender: event_sender,
        owner_wake: owner_wake.clone(),
    };
    let cancel_requested = Arc::new(AtomicBool::new(false));
    let finalization_lease = Arc::new(FinalizationLease::default());
    let unmap_confirmed = Arc::new(AtomicBool::new(false));
    let completion_published = Arc::new(AtomicBool::new(false));
    let runtime_cancel_requested = cancel_requested.clone();
    let runtime_finalization_lease = finalization_lease.clone();
    let runtime_unmap_confirmed = Arc::clone(&unmap_confirmed);
    let runtime_completion_published = Arc::clone(&completion_published);
    let thread = thread::Builder::new()
        .name("cookie-cutter-editor".to_owned())
        .spawn(move || {
            let _completion_wake = EditorCompletionWake {
                published: runtime_completion_published,
                owner_wake,
            };
            runtime::run(
                capture,
                config,
                command_receiver,
                wake,
                event_sender,
                runtime_cancel_requested,
                runtime_finalization_lease,
                runtime_unmap_confirmed.as_ref(),
                memory_budget,
                preload,
            )
        })?;
    Ok(EditorHandle {
        commands: command_sender,
        runtime_wake,
        cancel_requested,
        finalization_lease,
        unmap_confirmed,
        completion_published,
        events: event_receiver,
        thread: Some(thread),
    })
}

fn join_editor(
    thread: Option<JoinHandle<Result<EditorOutcome, EditorRuntimeError>>>,
) -> Result<EditorOutcome, EditorRuntimeError> {
    thread
        .ok_or(EditorRuntimeError::ControllerDisconnected)?
        .join()
        .map_err(|_| EditorRuntimeError::ThreadPanicked)?
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    use super::{
        CancellationResolution, EditorCancelReason, EditorCommand, EditorCommandError, EditorEvent,
        EditorEventSender, EditorHandle, EditorOutcome, FinalizationLease, FinalizationPublication,
        FinalizationRollbackOutcome,
    };

    #[test]
    fn batch_continuation_reclaims_only_the_matching_committed_lease() {
        let lease = FinalizationLease::default();
        assert!(lease.publish(7));
        assert!(lease.try_claim(7));
        assert!(!lease.continue_batch(7));
        assert!(lease.try_commit(7));
        assert!(!lease.continue_batch(8));
        assert!(lease.continue_batch(7));
        assert!(lease.try_commit(7));
        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::FinalizationCommitted
        );
        assert!(!lease.continue_batch(7));
    }

    #[test]
    fn published_editor_event_notifies_the_owner() {
        let (sender, receiver) = mpsc::channel();
        let notifications = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&notifications);
        let sender = EditorEventSender {
            sender,
            owner_wake: cookie_cutter_core::EventNotifier::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }),
        };

        sender.send(EditorEvent::NoRegionInstructionShown).unwrap();

        assert!(matches!(
            receiver.try_recv(),
            Ok(EditorEvent::NoRegionInstructionShown)
        ));
        assert_eq!(notifications.load(Ordering::Relaxed), 1);
    }

    fn handle_with_lease(lease: Arc<FinalizationLease>) -> EditorHandle {
        let (commands, _command_receiver) = mpsc::sync_channel(1);
        let (_events, event_receiver) = mpsc::channel();
        EditorHandle {
            commands,
            runtime_wake: cookie_cutter_core::EventNotifier::default(),
            cancel_requested: Arc::new(AtomicBool::new(false)),
            finalization_lease: lease,
            unmap_confirmed: Arc::new(AtomicBool::new(false)),
            completion_published: Arc::new(AtomicBool::new(false)),
            events: event_receiver,
            thread: None,
        }
    }

    #[test]
    fn queued_commands_and_dropped_controller_wake_the_runtime() {
        let wake = crate::owner_wake::OwnerWake::new().unwrap();
        let mut handle = handle_with_lease(Arc::new(FinalizationLease::default()));
        let (sender, receiver) = mpsc::sync_channel(1);
        handle.commands = sender;
        handle.runtime_wake = wake.notifier();
        let poll_ready = || {
            use rustix::event::{PollFd, PollFlags, Timespec, poll};
            let mut descriptors = [PollFd::new(&wake, PollFlags::IN)];
            poll(
                &mut descriptors,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                }),
            )
            .unwrap()
        };
        handle
            .send_command(EditorCommand::FinalizeSucceeded { request_id: 1 })
            .unwrap();
        assert_eq!(poll_ready(), 1);
        wake.drain().unwrap();
        assert!(receiver.try_recv().is_ok());
        assert_eq!(poll_ready(), 0);
        let (release, wait) = mpsc::channel();
        handle.thread = Some(std::thread::spawn(move || {
            wait.recv().unwrap();
            Ok(EditorOutcome::Cancelled {
                reason: EditorCancelReason::Command,
            })
        }));
        let cancelled = Arc::clone(&handle.cancel_requested);
        drop(handle);
        assert_eq!(poll_ready(), 1);
        assert!(cancelled.load(Ordering::Acquire));
        assert!(matches!(receiver.try_recv(), Ok(EditorCommand::Cancel)));
        release.send(()).unwrap();
    }

    #[test]
    fn stale_finalization_lease_cannot_be_claimed() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(17));
        lease.invalidate();
        let handle = handle_with_lease(lease);

        assert!(!handle.try_claim_finalization(17));
        assert!(!handle.finalization_lease.publish(18));
    }

    #[test]
    fn valid_finalization_lease_can_be_claimed() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(23));
        let handle = handle_with_lease(lease);

        assert!(handle.try_claim_finalization(23));
    }

    #[test]
    fn mismatched_claim_preserves_the_live_finalization_lease() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(29));
        let handle = handle_with_lease(lease);

        assert!(!handle.try_claim_finalization(28));
        assert!(!handle.try_claim_finalization(0));
        assert!(!handle.try_claim_finalization(u64::MAX - 1));
        assert!(!handle.try_claim_finalization(u64::MAX));
        assert!(handle.try_claim_finalization(29));
    }

    #[test]
    fn finalization_lease_can_be_claimed_exactly_once() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(31));
        let handle = handle_with_lease(lease);

        assert!(handle.try_claim_finalization(31));
        assert!(!handle.try_claim_finalization(31));
    }

    #[test]
    fn claimed_finalization_can_be_committed_exactly_once() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(37));
        let handle = handle_with_lease(lease);

        assert!(handle.try_claim_finalization(37));
        assert!(handle.try_commit_finalization(37));
        assert!(!handle.try_commit_finalization(37));
    }

    #[test]
    fn mismatched_commit_preserves_the_correlated_claim() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(41));
        let handle = handle_with_lease(lease);

        assert!(handle.try_claim_finalization(41));
        assert!(!handle.try_commit_finalization(40));
        assert!(!handle.try_commit_finalization(0));
        assert!(!handle.try_commit_finalization(u64::MAX));
        assert!(handle.try_commit_finalization(41));
    }

    #[test]
    fn terminal_cancellation_beats_late_destination_completion() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(43));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(43));

        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::CancellationWon
        );
        assert!(!handle.try_commit_finalization(43));
    }

    #[test]
    fn committed_destination_beats_late_cancellation() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(47));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(47));
        assert!(handle.try_commit_finalization(47));

        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::FinalizationCommitted
        );
        assert!(!handle.try_commit_finalization(47));
    }

    #[test]
    fn failed_publication_rolls_the_exact_commit_back_for_retry() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(49));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(49));
        assert!(handle.try_commit_finalization(49));

        assert_eq!(
            handle.rollback_committed_finalization(49),
            FinalizationRollbackOutcome::RetryAvailable
        );
        assert_eq!(
            handle.rollback_committed_finalization(49),
            FinalizationRollbackOutcome::Rejected
        );
        assert!(lease.publish(50));
        assert!(handle.try_claim_finalization(50));
        assert!(handle.try_commit_finalization(50));
    }

    #[test]
    fn cancellation_before_publication_rollback_cannot_revive_the_editor() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(51));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(51));
        assert!(handle.try_commit_finalization(51));
        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::FinalizationCommitted
        );

        assert_eq!(
            handle.rollback_committed_finalization(51),
            FinalizationRollbackOutcome::CancellationWon
        );
        assert!(!lease.publish(52));
        assert_eq!(
            handle.rollback_committed_finalization(51),
            FinalizationRollbackOutcome::Rejected
        );
    }

    #[test]
    fn cancellation_after_publication_rollback_closes_the_reusable_lease() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(55));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(55));
        assert!(handle.try_commit_finalization(55));
        assert_eq!(
            handle.rollback_committed_finalization(55),
            FinalizationRollbackOutcome::RetryAvailable
        );

        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::CancellationWon
        );
        assert!(!lease.publish(56));
    }

    #[test]
    fn success_remains_terminal_after_commit_wins_late_cancellation() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(57));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(57));
        assert!(handle.try_commit_finalization(57));
        assert_eq!(
            lease.resolve_cancellation(),
            CancellationResolution::FinalizationCommitted
        );

        // This is the same terminal invalidation performed when the correlated success
        // acknowledgment is consumed by the runtime.
        lease.invalidate();
        assert_eq!(
            handle.rollback_committed_finalization(57),
            FinalizationRollbackOutcome::Rejected
        );
        assert!(!lease.publish(58));
    }

    #[test]
    fn recoverable_failure_releases_only_its_claim_for_a_new_request() {
        let lease = Arc::new(FinalizationLease::default());
        assert!(lease.publish(53));
        let handle = handle_with_lease(lease.clone());
        assert!(handle.try_claim_finalization(53));

        lease.release_failed_request(53);
        assert!(!handle.try_commit_finalization(53));
        assert!(lease.publish(54));
        assert!(handle.try_claim_finalization(54));
        assert!(handle.try_commit_finalization(54));
    }

    #[test]
    fn cancellation_cannot_be_starved_by_a_full_ack_queue() {
        let (commands, command_receiver) = mpsc::sync_channel(1);
        commands
            .try_send(EditorCommand::FinalizeSucceeded { request_id: 9 })
            .unwrap();
        let (_events, event_receiver) = mpsc::channel();
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let (finish_sender, finish_receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            finish_receiver.recv().unwrap();
            drop(command_receiver);
            Ok(EditorOutcome::Cancelled {
                reason: EditorCancelReason::Command,
            })
        });
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let notified = Arc::clone(&wakes);
        let mut handle = EditorHandle {
            commands,
            runtime_wake: cookie_cutter_core::EventNotifier::new(move || {
                notified.fetch_add(1, Ordering::Relaxed);
            }),
            cancel_requested: cancel_requested.clone(),
            finalization_lease: Arc::new(FinalizationLease::default()),
            unmap_confirmed: Arc::new(AtomicBool::new(false)),
            completion_published: Arc::new(AtomicBool::new(false)),
            events: event_receiver,
            thread: Some(thread),
        };

        assert_eq!(handle.finalize_succeeded(10), Err(EditorCommandError::Busy));
        assert_eq!(handle.cancel(), Ok(()));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(cancel_requested.load(Ordering::Acquire));
        finish_sender.send(()).unwrap();
        assert!(matches!(
            handle.finish(),
            Ok(EditorOutcome::Cancelled {
                reason: EditorCancelReason::Command
            })
        ));
    }

    #[test]
    fn controller_cancellation_gate_suppresses_late_event_publication() {
        let lease = Arc::new(FinalizationLease::default());
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let event_published = Arc::new(AtomicBool::new(false));
        let (cancel_locked, cancellation_is_locked) = mpsc::sync_channel(1);
        let (release_cancel, cancellation_may_finish) = mpsc::sync_channel(1);
        let cancel_lease = Arc::clone(&lease);
        let cancel_token = Arc::clone(&cancel_requested);
        let cancellation = std::thread::spawn(move || {
            let _guard = cancel_lease.lock_publication();
            cancel_token.store(true, Ordering::Release);
            cancel_lease.resolve_cancellation();
            cancel_locked.send(()).unwrap();
            cancellation_may_finish.recv().unwrap();
        });
        cancellation_is_locked.recv().unwrap();

        let publish_lease = Arc::clone(&lease);
        let publish_token = Arc::clone(&cancel_requested);
        let sink_mark = Arc::clone(&event_published);
        let (publisher_started, publisher_is_started) = mpsc::sync_channel(1);
        let publication_thread = std::thread::spawn(move || {
            publisher_started.send(()).unwrap();
            publish_lease
                .publish_event_if_active(61, &publish_token, || {
                    sink_mark.store(true, Ordering::Release);
                    Ok::<(), ()>(())
                })
                .unwrap()
        });
        publisher_is_started.recv().unwrap();
        release_cancel.send(()).unwrap();

        cancellation.join().unwrap();
        assert_eq!(
            publication_thread.join().unwrap(),
            FinalizationPublication::Cancelled
        );
        assert!(!event_published.load(Ordering::Acquire));
        assert!(!lease.try_claim(61));
    }
}
