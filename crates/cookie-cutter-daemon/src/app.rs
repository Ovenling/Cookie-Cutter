use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use cookie_cutter_core::{
    Config, EventNotifier, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation, MemoryError,
    OutputGeometry, Point, config::NotificationActionConfig,
};
use cookie_cutter_daemon::{
    AtomicSaveError, ConfigLoader, DispatchRequest, EditorCommandError, EditorEvent,
    EditorFinalizeAction, EditorHandle, EditorOutcome, EditorPreload, FinalizationRollbackOutcome,
    FinalizedExport, LifecycleEvent, PreparedCapture, PreparedSave, SaveTarget, SaveTimestamp,
    SessionMachine, ToApiError, WaylandStatus, XdgSaveRoots, capture_options,
    prepare_capture_budgeted_cancellable, prepare_imported_image_budgeted_cancellable,
    select_capture_backend, spawn_editor_preloaded,
};
use cookie_cutter_ipc::{
    ApiError, ApiErrorCode, CaptureBeginResult, CaptureCancelResult, CaptureTerminalEvent,
    ConfigReloadResult, DaemonPingResult, DaemonState, DaemonStatusResult, ImageMemoryStatus,
    NotificationActionOverrides, NotificationOverrides, ProtocolRange, RequestBody, Response,
    ResponseResult, RuntimeServiceStatus,
};
use cookie_cutter_wayland::{
    BackendHealth, BackendHealthState, CapabilityReport, CaptureBackend, ClipboardBackend,
    ClipboardEvent, ClipboardLifecycle, ClipboardService, ClipboardServiceConfig,
    ClipboardServiceError, MandatoryCapability, WaylandDiscovery, WlrCaptureError,
};
use uuid::Uuid;

use crate::desktop_notifications::{DesktopNotificationKind, DesktopNotificationService};

const MAPPING_GRACE: Duration = Duration::from_millis(500);
const FINALIZATION_DEADLINE: Duration = Duration::from_secs(10);
const ROLLBACK_DEADLINE: Duration = Duration::from_secs(2);
const ROLLBACK_POLL_INTERVAL: Duration = Duration::from_millis(10);
const EDITOR_ACK_DEADLINE: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub(crate) struct DaemonApp {
    config_loader: ConfigLoader,
    active_config: Config,
    hotkeys: crate::hotkeys::Hotkeys,
    machine: SessionMachine,
    report: Option<CapabilityReport>,
    backend_health: BackendHealth,
    wayland: WaylandStatus,
    startup: Option<ActiveStartup>,
    capture_teardown: Option<CaptureTeardown>,
    editor: Option<ActiveEditor>,
    parallel_editor_startup: bool,
    clipboard: Option<ClipboardService>,
    clipboard_ready: bool,
    save_teardown: Option<SaveTeardown>,
    deferred_editor_completion: Option<DeferredEditorCompletion>,
    image_memory: ImageMemoryBudget,
    owner_wake: EventNotifier,
    notifications: Option<DesktopNotificationService>,
    lifecycle: SessionLifecycle,
    fatal_error: Option<String>,
}

#[derive(Debug, Default)]
struct SessionLifecycle {
    locked: bool,
    sleeping: bool,
    pending_sleep_acknowledgement: bool,
}

impl SessionLifecycle {
    const fn blocks_capture(&self) -> bool {
        self.locked || self.sleeping
    }

    fn begin_sleep_acknowledgement(&mut self) -> bool {
        if self.pending_sleep_acknowledgement {
            return false;
        }
        self.pending_sleep_acknowledgement = true;
        true
    }
}

fn sleep_acknowledgement_ready_for_state(
    lifecycle: &SessionLifecycle,
    teardown_complete: bool,
    daemon_healthy: bool,
) -> bool {
    lifecycle.pending_sleep_acknowledgement && teardown_complete && daemon_healthy
}

#[derive(Debug)]
struct ActiveStartup {
    session_id: Uuid,
    started_at: Instant,
    capture_ready_at: Option<Instant>,
    /// Owned only while capture is starting; dropping startup also reaps the helper.
    editor_preload: Option<EditorPreload>,
    config: Config,
    backend: CaptureBackend,
    image_path: Option<PathBuf>,
    reply: PendingStartReply,
    phase: StartupPhase,
    deadline: Instant,
    cancellation_requested: bool,
    cancellation_deadline: Option<Instant>,
    cancel_reply: Option<PendingCancelReply>,
    shutdown_failure: Option<ApiError>,
}

#[derive(Debug)]
struct PendingStartReply {
    request_id: Uuid,
    reply: SyncSender<Response>,
    wait: bool,
}

#[derive(Debug)]
enum StartupPhase {
    Capturing {
        worker: CaptureWorker,
    },
    Mapping {
        handle: EditorHandle,
        topology_generation: u64,
        outputs: Vec<OutputGeometry>,
        imported_image_target: Option<String>,
        deadline: Instant,
    },
}

#[derive(Debug)]
enum CaptureWorkerError {
    Capture(WlrCaptureError),
    Other(ApiError),
}

#[derive(Debug)]
struct CaptureTeardown {
    worker: CaptureWorker,
    deadline: Instant,
    deferred_cancel: Option<DeferredCaptureCancel>,
}

#[derive(Debug)]
struct CaptureWorker {
    cancel: Arc<AtomicBool>,
    completion_published: Arc<AtomicBool>,
    result: Receiver<Result<PreparedCapture, CaptureWorkerError>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl CaptureWorker {
    fn is_finished(&self) -> bool {
        self.completion_published.load(Ordering::Acquire)
            || self
                .thread
                .as_ref()
                .is_none_or(thread::JoinHandle::is_finished)
    }
}

#[derive(Debug)]
struct DeferredCaptureCancel {
    session_id: Uuid,
    start_reply: PendingStartReply,
    cancel_reply: Option<PendingCancelReply>,
    failure: Option<ApiError>,
}

#[derive(Debug)]
struct PendingCancelReply {
    request_id: Uuid,
    reply: SyncSender<Response>,
}

#[derive(Debug)]
enum StartupAdvance {
    None,
    CaptureFinished(Result<PreparedCapture, CaptureWorkerError>),
    MappingComplete,
    Cancelled,
    CancellationTimedOut,
    Failed(ApiError),
}

#[derive(Debug)]
struct ActiveEditor {
    session_id: Uuid,
    handle: EditorHandle,
    waiter: Option<PendingWait>,
    config: Config,
    outputs: Vec<OutputGeometry>,
    imported_image_target: Option<String>,
    pending: Option<PendingFinalization>,
    batch: Option<BatchFinalization>,
    save_stage: Option<SaveStage>,
    pantry_transfer: Option<cookie_cutter_daemon::pantry::Transfer>,
    rolling_pin_transfer: Option<cookie_cutter_daemon::rolling_pin::Transfer>,
    terminal: Option<CaptureTerminalEvent>,
    cancellation_requested: bool,
    cancellation_deadline: Option<Instant>,
    cancel_reply: Option<PendingCancelReply>,
    shutdown_failure: Option<ApiError>,
}

#[derive(Debug)]
struct BatchFinalization {
    action: EditorFinalizeAction,
    remaining: VecDeque<Arc<FinalizedExport>>,
    completed: usize,
    total: usize,
}

#[derive(Debug)]
struct PendingWait {
    request_id: Uuid,
    reply: SyncSender<Response>,
}

#[derive(Debug, Clone, Copy)]
enum PendingFinalization {
    Clipboard {
        editor_request_id: u64,
        clipboard_request_id: u64,
        deadline: Instant,
    },
    Pin {
        editor_request_id: u64,
        deadline: Instant,
    },
    Save {
        editor_request_id: u64,
        deadline: Instant,
    },
    Pantry {
        editor_request_id: u64,
        deadline: Instant,
    },
}

impl PendingFinalization {
    const fn editor_request_id(self) -> u64 {
        match self {
            Self::Clipboard {
                editor_request_id, ..
            }
            | Self::Pin {
                editor_request_id, ..
            }
            | Self::Save {
                editor_request_id, ..
            }
            | Self::Pantry {
                editor_request_id, ..
            } => editor_request_id,
        }
    }

    const fn deadline(self) -> Instant {
        match self {
            Self::Clipboard { deadline, .. }
            | Self::Pin { deadline, .. }
            | Self::Save { deadline, .. }
            | Self::Pantry { deadline, .. } => deadline,
        }
    }
}

#[derive(Debug)]
struct SaveStageWorker {
    cancel: Arc<AtomicBool>,
    completion_published: Arc<AtomicBool>,
    thread: thread::JoinHandle<Result<PreparedSave, SaveStageError>>,
}

impl SaveStageWorker {
    fn is_finished(&self) -> bool {
        self.completion_published.load(Ordering::Acquire) || self.thread.is_finished()
    }
}

struct WorkerCompletionWake {
    published: Arc<AtomicBool>,
    owner_wake: EventNotifier,
}

impl Drop for WorkerCompletionWake {
    fn drop(&mut self) {
        self.published.store(true, Ordering::Release);
        self.owner_wake.notify();
    }
}

#[derive(Debug)]
struct SaveTeardown {
    worker: SaveStageWorker,
    deadline: Instant,
}

#[derive(Debug)]
struct DeferredEditorCompletion {
    session_id: Uuid,
    waiter: Option<PendingWait>,
    cancel_reply: Option<PendingCancelReply>,
    terminal: CaptureTerminalEvent,
}

#[derive(Debug)]
enum SaveStageError {
    Cancelled,
    Failed(ApiError),
    CleanupFailed(ApiError),
}

#[derive(Debug)]
enum SaveStage {
    Writing(SaveStageWorker),
    Ready(PreparedSave),
}

impl SaveStage {
    fn owner_deadline(&self, finalization_deadline: Instant, now: Instant) -> Instant {
        match self {
            Self::Writing(_) => finalization_deadline,
            // Publication deliberately happens on a separate owner-loop turn so
            // queued cancellation can win. That turn must not wait for a new
            // external event (or the finalization timeout).
            Self::Ready(_) => now,
        }
    }
}

fn retain_nearest_deadline(nearest: &mut Option<Instant>, candidate: Instant) {
    if nearest.is_none_or(|current| candidate < current) {
        *nearest = Some(candidate);
    }
}

fn deadline_timeout(nearest: Option<Instant>, now: Instant) -> Option<Duration> {
    nearest.map(|deadline| deadline.saturating_duration_since(now))
}

fn apply_notification_overrides(
    config: &mut Config,
    overrides: NotificationOverrides,
) -> Result<(), ApiError> {
    if let Some(enabled) = overrides.enabled {
        config.notifications.enabled = enabled;
    }
    if let Some(timeout_ms) = overrides.timeout_ms {
        config.notifications.timeout_ms = timeout_ms;
    }
    apply_notification_action_overrides(&mut config.notifications.copy, overrides.copy);
    apply_notification_action_overrides(&mut config.notifications.save, overrides.save);
    config.validate().map_err(|_| {
        ApiError::new(
            ApiErrorCode::InvalidRequest,
            "the notification overrides are invalid",
        )
    })
}

fn apply_notification_action_overrides(
    config: &mut NotificationActionConfig,
    overrides: NotificationActionOverrides,
) {
    if let Some(enabled) = overrides.enabled {
        config.enabled = Some(enabled);
    }
    if let Some(title) = overrides.title {
        config.title = Some(title);
    }
    if let Some(body) = overrides.body {
        config.body = Some(body);
    }
    if let Some(timeout_ms) = overrides.timeout_ms {
        config.timeout_ms = Some(timeout_ms);
    }
}

fn clipboard_config() -> ClipboardServiceConfig {
    ClipboardServiceConfig {
        x11: ovenling_hotkeys::x11_session(),
        retry_startup: true,
        maximum_png_bytes: usize::MAX,
        ..ClipboardServiceConfig::default()
    }
}

impl DaemonApp {
    pub(crate) fn new(
        config_loader: ConfigLoader,
        active_config: Config,
        report: Option<CapabilityReport>,
        owner_wake: EventNotifier,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let backend_health = BackendHealth::default();
        let wayland = report.as_ref().map_or_else(
            || {
                if ovenling_hotkeys::x11_session() {
                    WaylandStatus::x11()
                } else {
                    WaylandStatus::disconnected("Wayland connection unavailable")
                }
            },
            |report| {
                WaylandStatus::from_report_with_health(
                    report,
                    active_config.capture.preferred_backend,
                    &backend_health,
                )
            },
        );
        let image_memory =
            ImageMemoryBudget::new(active_config.limits.maximum_image_memory_bytes());
        // The shared counter is the reloadable policy limit. Keep this static
        // API guard address-space-wide so raising the configured limit does not
        // require replacing a live clipboard service.
        let clipboard = Some(ClipboardService::spawn_with_budget_and_notifier(
            clipboard_config(),
            image_memory.clone(),
            owner_wake.clone(),
        )?);
        let mut machine = SessionMachine::default();
        machine.mark_ready()?;
        let mut hotkeys = crate::hotkeys::Hotkeys::default();
        if let Err(error) = hotkeys.apply(&active_config, &owner_wake) {
            eprintln!("cookie-cutterd: global shortcut unavailable: {error}");
        }
        Ok(Self {
            hotkeys,
            config_loader,
            active_config,
            machine,
            report,
            backend_health,
            wayland,
            startup: None,
            capture_teardown: None,
            editor: None,
            parallel_editor_startup: false,
            clipboard,
            clipboard_ready: false,
            save_teardown: None,
            deferred_editor_completion: None,
            image_memory,
            owner_wake,
            notifications: None,
            lifecycle: SessionLifecycle::default(),
            fatal_error: None,
        })
    }

    #[must_use]
    pub(crate) fn capture_registry_ready(&self) -> bool {
        self.wayland.capture_registry_ready()
    }

    pub(crate) fn install_report(&mut self, report: CapabilityReport) {
        self.wayland = WaylandStatus::from_report_with_health(
            &report,
            self.active_config.capture.preferred_backend,
            &self.backend_health,
        );
        self.report = Some(report);
    }

    pub(crate) fn mark_wayland_disconnected(&mut self, reason: impl Into<String>) {
        self.wayland = WaylandStatus::disconnected(reason);
        self.report = None;
        self.fatal_error
            .get_or_insert_with(|| "the Wayland compositor connection was lost".to_owned());
    }

    fn mark_fatal(&mut self, reason: impl Into<String>) {
        self.fatal_error.get_or_insert_with(|| reason.into());
    }

    pub(crate) fn take_fatal_error(&mut self) -> Option<String> {
        self.fatal_error.take()
    }

    /// Returns the nearest owner-thread deadline, or `None` when published
    /// events are the only remaining work source.
    pub(crate) fn owner_wait_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut nearest = None;
        let mut include = |deadline| retain_nearest_deadline(&mut nearest, deadline);

        if let Some(startup) = self.startup.as_ref() {
            include(startup.deadline);
            if let Some(deadline) = startup.cancellation_deadline {
                include(deadline);
            }
            match &startup.phase {
                StartupPhase::Mapping { deadline, .. } => include(*deadline),
                StartupPhase::Capturing { .. } => {}
            }
        }
        if let Some(teardown) = self.capture_teardown.as_ref() {
            include(teardown.deadline);
        }
        if let Some(editor) = self.editor.as_ref() {
            if let Some(deadline) = editor.cancellation_deadline {
                include(deadline);
            }
            if let Some(pending) = editor.pending {
                include(
                    editor
                        .save_stage
                        .as_ref()
                        .map_or(pending.deadline(), |stage| {
                            stage.owner_deadline(pending.deadline(), now)
                        }),
                );
            }
        }
        if let Some(teardown) = self.save_teardown.as_ref() {
            include(teardown.deadline);
        }

        deadline_timeout(nearest, now)
    }

    /// A terminal capture still owns its session slot while asynchronous
    /// rollback or a retained client response is outstanding.
    fn capture_cleanup_complete(&self) -> bool {
        self.capture_teardown.is_none()
            && self.save_teardown.is_none()
            && self.deferred_editor_completion.is_none()
    }

    pub(crate) fn dispatch(
        &mut self,
        dispatch: DispatchRequest,
        _discovery: &mut Option<WaylandDiscovery>,
    ) {
        let DispatchRequest { request, reply } = dispatch;
        let request_id = request.request_id;
        match request.body {
            RequestBody::CaptureBegin(params) => {
                if let Err(error) = self.begin_capture(
                    params.wait,
                    None,
                    params.notifications,
                    request_id,
                    reply.clone(),
                ) {
                    let _ = reply.send(Response::failure(request_id, error));
                }
            }
            RequestBody::ImageOpen(params) => {
                if let Err(error) = self.begin_capture(
                    false,
                    Some(params.path),
                    params.notifications,
                    request_id,
                    reply.clone(),
                ) {
                    let _ = reply.send(Response::failure(request_id, error));
                }
            }
            RequestBody::CaptureCancel(params) => {
                let response = match self.cancel_capture(
                    params.session_id,
                    Some(PendingCancelReply {
                        request_id,
                        reply: reply.clone(),
                    }),
                ) {
                    Ok(Some(result)) => {
                        Response::success(request_id, ResponseResult::CaptureCancel(result))
                    }
                    Ok(None) => return,
                    Err(error) => Response::failure(request_id, error),
                };
                let _ = reply.send(response);
            }
            RequestBody::DaemonPing(_) => {
                let result = ResponseResult::Ping(DaemonPingResult {
                    ready: daemon_ready_for_state(
                        self.fatal_error.is_none(),
                        self.machine.state() == DaemonState::Idle,
                        !self.lifecycle.blocks_capture(),
                        self.capture_cleanup_complete(),
                        self.wayland.capture_registry_ready(),
                        self.runtime_services_ready(),
                    ),
                    daemon_version: env!("CARGO_PKG_VERSION").into(),
                    protocol: ProtocolRange::default(),
                });
                let _ = reply.send(Response::success(request_id, result));
            }
            RequestBody::DaemonStatus(_) => {
                let result = ResponseResult::Status(self.status());
                let _ = reply.send(Response::success(request_id, result));
            }
            RequestBody::ConfigReload(_) => {
                let response = match self.reload() {
                    Ok(result) => Response::success(request_id, result),
                    Err(error) => Response::failure(request_id, error),
                };
                let _ = reply.send(response);
            }
        }
    }

    pub(crate) fn enable_parallel_editor_startup(&mut self) {
        self.parallel_editor_startup = true;
    }

    pub(crate) fn process_hotkeys(&mut self) {
        if self.hotkeys.take_press() && self.machine.state() == DaemonState::Idle {
            // A shortcut has no waiting CLI client. Keep the same non-waiting
            // request path, including clipboard, lifecycle and cleanup guards.
            let (reply, _) = mpsc::sync_channel(1);
            if let Err(error) = self.begin_capture(
                false,
                None,
                NotificationOverrides::default(),
                Uuid::new_v4(),
                reply,
            ) && error.code != ApiErrorCode::CaptureBusy
            {
                eprintln!("cookie-cutterd: shortcut capture failed: {}", error.message);
            }
        }
    }

    pub(crate) fn tick(&mut self) {
        self.poll_capture_teardown();
        self.poll_save_teardown();
        self.expire_editor_cancellation();
        // Reap a terminal editor before accepting any queued destination
        // acknowledgement. In particular, Escape may finish the editor while
        // a Rolling Pin response is already queued; cancellation must win
        // before that handoff can be accepted.
        self.finish_editor_if_ready();
        // Resolve deadlines before consuming destination acknowledgements or
        // publishing a staged save. This keeps a ready worker/event from
        // committing just after its advertised finalization deadline.
        self.expire_pending_finalization();
        self.advance_startup();
        // A terminal editor can leave a queued FinalizeRequested event behind.
        // Reap it before inspecting that queue so an already-cancelled session
        // cannot start a destination side effect.
        self.finish_editor_if_ready();
        self.drain_editor_events();
        self.advance_save_stage();
        self.advance_pantry_transfer();
        self.advance_rolling_pin_transfer();
        self.finish_editor_if_ready();
        self.drain_clipboard_events();
        self.reconcile_clipboard_status();
        self.expire_pending_finalization();
        self.finish_editor_if_ready();
    }

    fn expire_editor_cancellation(&mut self) {
        let timed_out = self.editor.as_ref().is_some_and(|active| {
            active.cancellation_requested
                && !active.handle.is_finished()
                && active
                    .cancellation_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
        });
        if timed_out {
            if let Some(active) = self.editor.as_mut() {
                active.cancellation_deadline = None;
            }
            self.mark_fatal("the active editor did not finish cancellation before its deadline");
        }
    }

    pub(crate) fn reload_from_signal(&mut self) -> Result<(), ApiError> {
        self.reload().map(|_| ())
    }

    pub(crate) fn handle_lifecycle_event(&mut self, event: LifecycleEvent) {
        match event {
            LifecycleEvent::Locked => {
                self.lifecycle.locked = true;
                self.enter_lifecycle_inactive();
            }
            LifecycleEvent::SleepStarting => {
                if !self.lifecycle.begin_sleep_acknowledgement() {
                    self.mark_fatal("logind delivered overlapping sleep transitions");
                }
                self.lifecycle.sleeping = true;
                self.enter_lifecycle_inactive();
            }
            LifecycleEvent::Unlocked => {
                self.lifecycle.locked = false;
            }
            LifecycleEvent::SleepFinished => {
                if self.lifecycle.pending_sleep_acknowledgement {
                    self.mark_fatal(
                        "logind resumed before suspend teardown was safely acknowledged",
                    );
                }
                self.lifecycle.sleeping = false;
            }
            LifecycleEvent::MonitorFailed(_) => self.mark_lifecycle_monitor_lost(),
        }
    }

    pub(crate) fn mark_lifecycle_monitor_lost(&mut self) {
        self.mark_fatal("logind lifecycle monitoring stopped unexpectedly");
    }

    pub(crate) fn sleep_acknowledgement_ready(&self) -> bool {
        sleep_acknowledgement_ready_for_state(
            &self.lifecycle,
            self.startup.is_none()
                && self.capture_teardown.is_none()
                && self.editor.is_none()
                && self.save_teardown.is_none()
                && self.deferred_editor_completion.is_none(),
            self.fatal_error.is_none(),
        )
    }

    pub(crate) fn complete_sleep_acknowledgement(&mut self) {
        debug_assert!(self.sleep_acknowledgement_ready());
        self.lifecycle.pending_sleep_acknowledgement = false;
    }

    pub(crate) fn fail_sleep_acknowledgement(&mut self) {
        self.mark_fatal("logind suspend teardown could not be acknowledged");
    }

    fn enter_lifecycle_inactive(&mut self) {
        if let Some(session_id) = self
            .startup
            .as_ref()
            .map(|active| active.session_id)
            .or_else(|| self.editor.as_ref().map(|active| active.session_id))
            && self.cancel_capture(Some(session_id), None).is_err()
        {
            self.mark_fatal("an active editor could not be cancelled for lock or suspend");
        }
    }

    pub(crate) fn shutdown(&mut self, failure: Option<ApiError>) -> Result<(), ApiError> {
        self.parallel_editor_startup = false;
        if let Some(error) = failure {
            self.fail_capture_for_shutdown(error);
        } else if let Some(session_id) = self
            .startup
            .as_ref()
            .map(|active| active.session_id)
            .or_else(|| self.editor.as_ref().map(|active| active.session_id))
            && let Err(error) = self.cancel_capture(Some(session_id), None)
        {
            self.observe_fatal_api_error(&error);
            self.mark_fatal("the active capture could not be cancelled during shutdown");
        }
        let deadline = Instant::now() + ROLLBACK_DEADLINE;
        while self.startup.is_some()
            || self.capture_teardown.is_some()
            || self.editor.is_some()
            || self.save_teardown.is_some()
            || self.deferred_editor_completion.is_some()
        {
            self.tick();
            if self.startup.is_none()
                && self.capture_teardown.is_none()
                && self.editor.is_none()
                && self.save_teardown.is_none()
                && self.deferred_editor_completion.is_none()
            {
                break;
            }
            if Instant::now() >= deadline {
                self.fail_unfinished_shutdown();
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if let Some(clipboard) = self.clipboard.take()
            && clipboard.shutdown().is_err()
        {
            self.mark_fatal("the clipboard service did not stop cleanly");
        }

        if let Some(mut notifications) = self.notifications.take() {
            notifications.shutdown();
        }
        self.fatal_error.as_ref().map_or(Ok(()), |_| {
            Err(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "daemon teardown could not be confirmed",
            ))
        })
    }

    fn fail_unfinished_shutdown(&mut self) {
        let error = ApiError::new(
            ApiErrorCode::RequestTimeout,
            "daemon teardown exceeded its bounded shutdown deadline",
        );
        if let Some(startup) = self.startup.take() {
            if let StartupPhase::Mapping { handle, .. } = &startup.phase
                && !handle.is_unmap_confirmed()
            {
                self.mark_fatal("the editor overlay unmap was not confirmed before shutdown");
            }
            let _ = self
                .machine
                .session_failed(startup.session_id, error.clone());
            send_start_terminal(
                &startup.reply,
                startup.session_id,
                self.machine.state(),
                CaptureTerminalEvent::Failed {
                    error: error.clone(),
                },
            );
            send_cancel_failure(startup.cancel_reply, error.clone());
        }
        if let Some(teardown) = self.capture_teardown.take()
            && let Some(deferred) = teardown.deferred_cancel
        {
            self.fail_deferred_capture_cancel(deferred, error.clone());
        }
        if let Some(mut active) = self.editor.take() {
            if !active.handle.is_unmap_confirmed() {
                self.mark_fatal("the active editor unmap was not confirmed before shutdown");
            }
            let _ = active.handle.cancel();
            let _ = self
                .machine
                .session_failed(active.session_id, error.clone());
            send_waiter(
                active.waiter.take(),
                active.session_id,
                self.machine.state(),
                CaptureTerminalEvent::Failed {
                    error: error.clone(),
                },
            );
            send_cancel_failure(active.cancel_reply.take(), error.clone());
        }
        if self.save_teardown.take().is_some() {
            // A save worker never publishes its private staged inode; only the
            // owner can do that. On the process-exit fallback, dropping this
            // unfinished JoinHandle detaches only that non-publishing cleanup
            // worker after every client receives an explicit failure.
            self.mark_fatal("the private save staging worker exceeded its shutdown deadline");
        }
        if let Some(mut completion) = self.deferred_editor_completion.take() {
            completion.terminal = CaptureTerminalEvent::Failed {
                error: error.clone(),
            };
            self.send_editor_completion(completion);
        }
        self.mark_fatal("daemon teardown exceeded its bounded shutdown deadline");
    }

    fn fail_capture_for_shutdown(&mut self, error: ApiError) {
        if let Some(teardown) = self.capture_teardown.as_mut() {
            if let Some(deferred) = teardown.deferred_cancel.as_mut() {
                deferred.failure = Some(error);
            }
            return;
        }
        if let Some(startup) = self.startup.as_mut()
            && let StartupPhase::Mapping { handle, .. } = &startup.phase
        {
            let _ = handle.cancel();
            startup.cancellation_requested = true;
            startup.cancellation_deadline = Some(Instant::now() + ROLLBACK_DEADLINE);
            startup.shutdown_failure = Some(error);
            return;
        }
        if let Some(startup) = self.startup.take() {
            let ActiveStartup {
                session_id,
                reply,
                phase,
                ..
            } = startup;
            match phase {
                StartupPhase::Capturing { worker } => {
                    self.start_capture_teardown(
                        worker,
                        Some(DeferredCaptureCancel {
                            session_id,
                            start_reply: reply,
                            cancel_reply: None,
                            failure: Some(error),
                        }),
                    );
                    return;
                }
                StartupPhase::Mapping { .. } => unreachable!("mapping shutdown stays active"),
            }
        }
        if let Some(active) = self.editor.as_mut() {
            Self::request_save_cancel(active.save_stage.as_ref());
            let _ = active.handle.cancel();
            active.cancellation_requested = true;
            active.cancellation_deadline = Some(Instant::now() + ROLLBACK_DEADLINE);
            active.shutdown_failure = Some(error);
        }
    }

    fn begin_capture(
        &mut self,
        wait: bool,
        image: Option<PathBuf>,
        notification_overrides: NotificationOverrides,
        request_id: Uuid,
        reply: SyncSender<Response>,
    ) -> Result<(), ApiError> {
        self.poll_capture_teardown();
        self.poll_save_teardown();
        let started_at = Instant::now();
        if !self.capture_cleanup_complete() {
            return Err(ApiError::new(
                ApiErrorCode::CaptureBusy,
                "the previous capture session is still being removed",
            ));
        }
        if self.lifecycle.blocks_capture() {
            return Err(ApiError::new(
                ApiErrorCode::CaptureBusy,
                "capture is unavailable while the graphical session is locked or suspending",
            ));
        }
        let image_path = image;
        let imported_image = image_path.is_some();
        if !imported_image && !self.wayland.capture_registry_ready() {
            let diagnostic = if self.wayland.missing_mandatory.is_empty() {
                "mandatory Wayland capture capabilities are unavailable".to_owned()
            } else {
                self.wayland.missing_mandatory.join("; ")
            };
            return Err(ApiError::new(ApiErrorCode::ProtocolUnavailable, diagnostic));
        }
        let mut config = self.active_config.clone();
        apply_notification_overrides(&mut config, notification_overrides)?;
        let backend =
            if self.wayland.backend.selected == Some(cookie_cutter_ipc::CaptureBackend::X11) {
                CaptureBackend::X11
            } else {
                let report = self.report.clone().ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::WaylandDisconnected,
                        "Wayland discovery is unavailable",
                    )
                })?;
                let missing = report
                    .missing_mandatory()
                    .into_iter()
                    .filter(|missing| {
                        !(imported_image
                            || self.wayland.backend.selected
                                == Some(cookie_cutter_ipc::CaptureBackend::Portal))
                            || missing.capability != MandatoryCapability::CaptureBackend
                    })
                    .map(|missing| missing.diagnostic)
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    return Err(ApiError::new(
                        ApiErrorCode::ProtocolUnavailable,
                        missing.join("; "),
                    ));
                }
                let selected_backend = select_capture_backend(
                    &report,
                    config.capture.preferred_backend,
                    &self.backend_health,
                );
                match selected_backend {
                    Ok(backend) => backend,
                    Err(_) if imported_image => CaptureBackend::WlrScreencopy,
                    Err(error) => {
                        return Err(ApiError::new(
                            ApiErrorCode::ProtocolUnavailable,
                            error.to_string(),
                        ));
                    }
                }
            };
        let session_id = self.machine.begin_capture().map_err(ApiError::from)?;
        let reply = PendingStartReply {
            request_id,
            reply,
            wait,
        };
        let worker = match spawn_capture_worker(
            backend,
            image_path.clone(),
            config.clone(),
            self.image_memory.clone(),
            self.owner_wake.clone(),
        ) {
            Ok(worker) => worker,
            Err(error) => {
                self.rollback_start(session_id, error.clone());
                return Err(error);
            }
        };
        let mut startup_budget =
            Duration::from_millis(u64::from(config.capture.capture_timeout_ms).saturating_mul(2))
                + MAPPING_GRACE;
        if backend == CaptureBackend::Portal && !imported_image {
            startup_budget += cookie_cutter_daemon::portal::PERMISSION_TIMEOUT;
        }
        self.startup = Some(ActiveStartup {
            session_id,
            started_at,
            capture_ready_at: None,
            // Capture preparation is already running. egui initializes
            // concurrently without mapping any windows or retaining idle resources.
            // If this optional launch fails, the editor can retry after capture.
            editor_preload: self
                .parallel_editor_startup
                .then(EditorPreload::new)
                .and_then(Result::ok),
            config,
            backend,
            image_path,
            reply,
            phase: StartupPhase::Capturing { worker },
            deadline: Instant::now() + startup_budget,
            cancellation_requested: false,
            cancellation_deadline: None,
            cancel_reply: None,
            shutdown_failure: None,
        });
        Ok(())
    }

    fn rollback_start(&mut self, session_id: Uuid, error: ApiError) {
        if let Err(state_error) = self.machine.session_failed(session_id, error) {
            eprintln!("cookie-cutterd: capture rollback invariant failed: {state_error}");
        }
    }

    fn advance_startup(&mut self) {
        // A capture can cross several already-ready boundaries in one owner
        // tick, but the bound prevents an accidental lifecycle spin.
        for _ in 0..4 {
            let advance = self.poll_startup();
            match advance {
                StartupAdvance::None => return,
                StartupAdvance::CaptureFinished(Ok(prepared)) => {
                    self.capture_worker_succeeded(prepared);
                }
                StartupAdvance::CaptureFinished(Err(CaptureWorkerError::Capture(error))) => {
                    let backend = self
                        .startup
                        .as_ref()
                        .expect("capture result belongs to a startup")
                        .backend;
                    self.mark_backend_failure(backend, &error);
                    if let Some(report) = self.report.clone() {
                        self.install_report(report);
                    }
                    self.fail_completed_capture_startup(error.to_api_error());
                }
                StartupAdvance::CaptureFinished(Err(CaptureWorkerError::Other(error))) => {
                    self.fail_completed_capture_startup(error);
                }
                StartupAdvance::Failed(error) => self.fail_startup(error),
                StartupAdvance::MappingComplete => {
                    self.complete_startup_mapping();
                    return;
                }
                StartupAdvance::Cancelled => {
                    self.complete_startup_cancellation();
                    return;
                }
                StartupAdvance::CancellationTimedOut => {
                    self.mark_fatal(
                        "the startup editor did not finish its cancellation before the deadline",
                    );
                    return;
                }
            }
            if self.startup.is_none() {
                return;
            }
        }
    }

    fn poll_startup(&mut self) -> StartupAdvance {
        let Some(startup) = self.startup.as_mut() else {
            return StartupAdvance::None;
        };
        if startup.cancellation_requested {
            if startup
                .cancellation_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return StartupAdvance::CancellationTimedOut;
            }
            return match &mut startup.phase {
                StartupPhase::Capturing { .. } => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "capture cancellation was not moved to its teardown barrier",
                )),
                StartupPhase::Mapping { handle, .. } if handle.is_finished() => {
                    StartupAdvance::Cancelled
                }
                StartupPhase::Mapping { handle, .. } => {
                    // Keep the bounded editor event channel draining while its
                    // runtime unmaps; no event can revive a cancelled startup.
                    let _ = handle.try_event();
                    StartupAdvance::None
                }
            };
        }
        if Instant::now() >= startup.deadline {
            return StartupAdvance::Failed(ApiError::new(
                ApiErrorCode::CaptureTimeout,
                "capture startup exceeded its overall deadline",
            ));
        }
        match &mut startup.phase {
            StartupPhase::Capturing { worker } => match worker.result.try_recv() {
                Ok(result) => {
                    if worker
                        .thread
                        .take()
                        .is_some_and(|thread| thread.join().is_err())
                    {
                        return StartupAdvance::Failed(ApiError::new(
                            ApiErrorCode::InternalInvariant,
                            "the capture worker panicked after returning its result",
                        ));
                    }
                    StartupAdvance::CaptureFinished(result)
                }
                Err(TryRecvError::Empty) if worker.is_finished() => {
                    StartupAdvance::Failed(ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "the capture worker stopped without a result",
                    ))
                }
                Err(TryRecvError::Empty) => StartupAdvance::None,
                Err(TryRecvError::Disconnected) => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the capture worker stopped without a result",
                )),
            },
            StartupPhase::Mapping {
                handle,
                topology_generation,
                deadline,
                ..
            } => match handle.try_event() {
                Ok(Some(EditorEvent::Mapped {
                    topology_generation: mapped_generation,
                    ..
                })) if mapped_generation == *topology_generation => StartupAdvance::MappingComplete,
                Ok(Some(EditorEvent::Mapped { .. })) => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::OutputTopologyChanged,
                    "the editor mapped a stale output topology",
                )),
                Ok(Some(_)) => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the editor emitted an action before its mapping barrier",
                )),
                Ok(None) | Err(_) if handle.is_finished() => {
                    StartupAdvance::Failed(editor_stopped_before_mapping(handle))
                }
                Ok(None) if Instant::now() >= *deadline => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::OverlayFailed,
                    "the editor mapping barrier timed out",
                )),
                Ok(None) => StartupAdvance::None,
                Err(_) => StartupAdvance::Failed(ApiError::new(
                    ApiErrorCode::OverlayFailed,
                    "the editor event channel disconnected during mapping",
                )),
            },
        }
    }

    fn capture_worker_succeeded(&mut self, prepared: PreparedCapture) {
        self.startup
            .as_mut()
            .expect("capture startup is active")
            .capture_ready_at = Some(Instant::now());
        let (session_id, backend, config) = {
            let startup = self
                .startup
                .as_ref()
                .expect("capture result belongs to active startup");
            (startup.session_id, startup.backend, startup.config.clone())
        };
        if self
            .startup
            .as_ref()
            .is_some_and(|startup| startup.image_path.is_none())
        {
            self.mark_backend_healthy(backend);
        }
        if let Err(error) = self.machine.frames_ready(session_id) {
            self.fail_startup(ApiError::from(error));
            return;
        }
        let topology_generation = prepared.topology_generation;
        let outputs = prepared.output_geometries();
        let imported_image_target = prepared
            .imported_image
            .as_ref()
            .map(|imported| imported.target_output_name.clone());
        let preload = self
            .startup
            .as_mut()
            .expect("capture startup is active")
            .editor_preload
            .take();
        let Ok(handle) = spawn_editor_preloaded(
            prepared,
            config.clone(),
            self.image_memory.clone(),
            self.owner_wake.clone(),
            preload,
        ) else {
            self.fail_startup(ApiError::new(
                ApiErrorCode::OverlayFailed,
                "could not start the editor presentation thread",
            ));
            return;
        };
        self.startup
            .as_mut()
            .expect("startup remains active after editor spawn")
            .phase = StartupPhase::Mapping {
            handle,
            topology_generation,
            outputs,
            imported_image_target,
            deadline: Instant::now()
                + Duration::from_millis(u64::from(config.capture.capture_timeout_ms))
                + MAPPING_GRACE,
        };
    }

    fn complete_startup_mapping(&mut self) {
        let startup = self.startup.take().expect("mapping startup was active");
        if let Some(capture_ready) = startup.capture_ready_at {
            eprintln!(
                "Cookie Cutter startup: capture_prepare_ms={:.1} editor_first_frame_ms={:.1} total_ms={:.1}",
                capture_ready
                    .saturating_duration_since(startup.started_at)
                    .as_secs_f64()
                    * 1_000.0,
                capture_ready.elapsed().as_secs_f64() * 1_000.0,
                startup.started_at.elapsed().as_secs_f64() * 1_000.0
            );
        }
        let StartupPhase::Mapping {
            handle,
            outputs,
            imported_image_target,
            ..
        } = startup.phase
        else {
            unreachable!("mapping completion requires a mapping phase");
        };
        if let Err(error) = self.machine.overlays_mapped(startup.session_id) {
            self.cancel_editor_and_wait(handle);
            let error = ApiError::from(error);
            let _ = self
                .machine
                .session_failed(startup.session_id, error.clone());
            let _ = startup
                .reply
                .reply
                .send(Response::failure(startup.reply.request_id, error));
            return;
        }
        let result = CaptureBeginResult {
            session_id: startup.session_id,
            state: DaemonState::Editing,
            terminal: None,
        };
        let waiter = if startup.reply.wait {
            Some(PendingWait {
                request_id: startup.reply.request_id,
                reply: startup.reply.reply,
            })
        } else {
            let _ = startup.reply.reply.send(Response::success(
                startup.reply.request_id,
                ResponseResult::CaptureBegin(result),
            ));
            None
        };
        self.editor = Some(ActiveEditor {
            session_id: startup.session_id,
            handle,
            waiter,
            config: startup.config,
            outputs,
            imported_image_target,
            pending: None,
            batch: None,
            save_stage: None,
            pantry_transfer: None,
            rolling_pin_transfer: None,
            terminal: None,
            cancellation_requested: false,
            cancellation_deadline: None,
            cancel_reply: None,
            shutdown_failure: None,
        });
    }

    fn complete_startup_cancellation(&mut self) {
        let mut startup = self
            .startup
            .take()
            .expect("cancelled startup remained active");
        let teardown = match &mut startup.phase {
            StartupPhase::Mapping { handle, .. } => match handle.try_finish() {
                Some(Ok(EditorOutcome::Cancelled { .. })) => Ok(()),
                Some(Ok(EditorOutcome::Finalize { .. })) => Err(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the editor finalized while startup cancellation was pending",
                )),
                Some(Err(error)) => Err(error.to_api_error()),
                None => Err(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the editor cancellation barrier was not complete",
                )),
            },
            StartupPhase::Capturing { .. } => Err(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "capture cancellation bypassed its worker teardown barrier",
            )),
        };
        if let Err(error) = teardown {
            self.observe_fatal_api_error(&error);
            self.mark_fatal("the startup editor could not confirm overlay teardown");
            let _ = self
                .machine
                .session_failed(startup.session_id, error.clone());
            send_start_terminal(
                &startup.reply,
                startup.session_id,
                self.machine.state(),
                CaptureTerminalEvent::Failed {
                    error: error.clone(),
                },
            );
            send_cancel_failure(startup.cancel_reply.take(), error);
            return;
        }
        if let Some(error) = startup.shutdown_failure.take() {
            let _ = self
                .machine
                .session_failed(startup.session_id, error.clone());
            send_start_terminal(
                &startup.reply,
                startup.session_id,
                self.machine.state(),
                CaptureTerminalEvent::Failed {
                    error: error.clone(),
                },
            );
            send_cancel_failure(startup.cancel_reply.take(), error);
            return;
        }
        match self.machine.cancel(Some(startup.session_id)) {
            Ok(cancelled) => {
                send_start_terminal(
                    &startup.reply,
                    startup.session_id,
                    self.machine.state(),
                    CaptureTerminalEvent::Cancelled,
                );
                send_cancel_success(
                    startup.cancel_reply.take(),
                    true,
                    cancelled,
                    self.machine.state(),
                );
            }
            Err(error) => {
                let error = ApiError::from(error);
                send_start_terminal(
                    &startup.reply,
                    startup.session_id,
                    self.machine.state(),
                    CaptureTerminalEvent::Failed {
                        error: error.clone(),
                    },
                );
                send_cancel_failure(startup.cancel_reply.take(), error);
            }
        }
    }

    fn fail_startup(&mut self, error: ApiError) {
        if let Some(startup) = self.startup.as_mut()
            && let StartupPhase::Mapping { handle, .. } = &startup.phase
        {
            let _ = handle.cancel();
            startup.cancellation_requested = true;
            startup.cancellation_deadline = Some(Instant::now() + ROLLBACK_DEADLINE);
            startup.shutdown_failure = Some(error);
            return;
        }
        let Some(startup) = self.startup.take() else {
            return;
        };
        match startup.phase {
            StartupPhase::Capturing { worker } => {
                self.start_capture_teardown(
                    worker,
                    Some(DeferredCaptureCancel {
                        session_id: startup.session_id,
                        start_reply: startup.reply,
                        cancel_reply: startup.cancel_reply,
                        failure: Some(error),
                    }),
                );
            }
            StartupPhase::Mapping { .. } => unreachable!("mapping failure stays active"),
        }
    }

    fn fail_completed_capture_startup(&mut self, error: ApiError) {
        let Some(startup) = self.startup.take() else {
            return;
        };
        debug_assert!(matches!(startup.phase, StartupPhase::Capturing { .. }));
        self.observe_fatal_api_error(&error);
        if let Err(state_error) = self
            .machine
            .session_failed(startup.session_id, error.clone())
        {
            eprintln!("cookie-cutterd: completed capture rollback failed: {state_error}");
        }
        let _ = startup
            .reply
            .reply
            .send(Response::failure(startup.reply.request_id, error));
    }

    fn cancel_editor_and_wait(&mut self, mut handle: EditorHandle) {
        let _ = handle.cancel();
        match handle.finish() {
            Ok(EditorOutcome::Cancelled { .. }) => {}
            Ok(EditorOutcome::Finalize { .. }) => {
                self.mark_fatal("an editor finalized while its startup was being cancelled");
            }
            Err(error) => {
                let api_error = error.to_api_error();
                self.observe_fatal_api_error(&api_error);
                self.mark_fatal("the editor teardown barrier could not be confirmed");
            }
        }
    }

    fn start_capture_teardown(
        &mut self,
        worker: CaptureWorker,
        deferred_cancel: Option<DeferredCaptureCancel>,
    ) {
        debug_assert!(self.capture_teardown.is_none());
        worker.cancel.store(true, Ordering::Release);
        self.capture_teardown = Some(CaptureTeardown {
            worker,
            deadline: Instant::now() + ROLLBACK_DEADLINE,
            deferred_cancel,
        });
    }

    fn poll_capture_teardown(&mut self) {
        let (completion, deadline_expired) = match self.capture_teardown.as_ref() {
            Some(teardown) => match teardown.worker.result.try_recv() {
                Ok(_) => (Some(Ok(())), false),
                Err(TryRecvError::Disconnected) => (
                    Some(Err(ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "the cancelled capture worker stopped without a teardown result",
                    ))),
                    false,
                ),
                Err(TryRecvError::Empty) if teardown.worker.is_finished() => (
                    Some(Err(ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "the cancelled capture worker stopped without a teardown result",
                    ))),
                    false,
                ),
                Err(TryRecvError::Empty) if Instant::now() >= teardown.deadline => (
                    Some(Err(ApiError::new(
                        ApiErrorCode::CaptureTimeout,
                        "the cancelled capture worker did not stop before its teardown deadline",
                    ))),
                    true,
                ),
                Err(TryRecvError::Empty) => (None, false),
            },
            None => return,
        };
        let Some(completion) = completion else {
            return;
        };
        let mut teardown = self
            .capture_teardown
            .take()
            .expect("capture teardown completion was present");
        let worker_panicked =
            join_capture_worker_after_teardown(teardown.worker.thread.take(), deadline_expired);
        if worker_panicked {
            let error = ApiError::new(
                ApiErrorCode::InternalInvariant,
                "the cancelled capture worker panicked during teardown",
            );
            if let Some(deferred) = teardown.deferred_cancel {
                self.fail_deferred_capture_cancel(deferred, error);
            } else {
                self.mark_fatal("the cancelled capture worker panicked during teardown");
            }
            return;
        }
        if let Some(deferred) = teardown.deferred_cancel {
            match completion {
                Ok(()) => self.complete_deferred_capture_cancel(deferred),
                Err(error) => self.fail_deferred_capture_cancel(deferred, error),
            }
        } else if completion.is_err() {
            // A detached setup/capture worker cannot be killed safely. Exit the
            // daemon instead of advertising readiness or retaining a permanent
            // busy gate after its bounded cancellation grace period.
            self.mark_fatal("the cancelled capture worker did not stop within its deadline");
        }
    }

    fn complete_deferred_capture_cancel(&mut self, deferred: DeferredCaptureCancel) {
        if let Some(error) = deferred.failure {
            let _ = self
                .machine
                .session_failed(deferred.session_id, error.clone());
            send_start_terminal(
                &deferred.start_reply,
                deferred.session_id,
                self.machine.state(),
                CaptureTerminalEvent::Failed {
                    error: error.clone(),
                },
            );
            if let Some(reply) = deferred.cancel_reply {
                let _ = reply.reply.send(Response::failure(reply.request_id, error));
            }
            return;
        }
        let result = self
            .machine
            .cancel(Some(deferred.session_id))
            .map_err(ApiError::from);
        match result {
            Ok(cancelled) => {
                send_start_terminal(
                    &deferred.start_reply,
                    deferred.session_id,
                    self.machine.state(),
                    CaptureTerminalEvent::Cancelled,
                );
                if let Some(reply) = deferred.cancel_reply {
                    let result = CaptureCancelResult {
                        cancelled: true,
                        session_id: cancelled,
                        state: self.machine.state(),
                    };
                    let _ = reply.reply.send(Response::success(
                        reply.request_id,
                        ResponseResult::CaptureCancel(result),
                    ));
                }
            }
            Err(error) => self.fail_deferred_capture_cancel(deferred, error),
        }
    }

    fn fail_deferred_capture_cancel(&mut self, deferred: DeferredCaptureCancel, error: ApiError) {
        let _ = self
            .machine
            .session_failed(deferred.session_id, error.clone());
        let _ = deferred.start_reply.reply.send(Response::failure(
            deferred.start_reply.request_id,
            error.clone(),
        ));
        if let Some(reply) = deferred.cancel_reply {
            let _ = reply.reply.send(Response::failure(reply.request_id, error));
        }
        self.mark_fatal("capture cancellation teardown could not be confirmed");
    }

    fn start_save_teardown(&mut self, stage: Option<SaveStage>) {
        match stage {
            Some(SaveStage::Writing(worker)) => {
                worker.cancel.store(true, Ordering::Release);
                if self.save_teardown.is_some() {
                    self.mark_fatal("overlapping save teardown workers were requested");
                } else {
                    self.save_teardown = Some(SaveTeardown {
                        worker,
                        deadline: Instant::now() + ROLLBACK_DEADLINE,
                    });
                }
            }
            Some(SaveStage::Ready(prepared)) => self.discard_prepared_save(prepared),
            None => {}
        }
    }

    fn poll_save_teardown(&mut self) {
        let Some(teardown) = self.save_teardown.as_ref() else {
            return;
        };
        if !teardown.worker.is_finished() {
            if Instant::now() >= teardown.deadline {
                self.mark_fatal(
                    "the save staging worker did not stop before its teardown deadline",
                );
            }
            return;
        }
        let teardown = self
            .save_teardown
            .take()
            .expect("finished save teardown remained installed");
        match teardown.worker.thread.join() {
            Ok(Err(SaveStageError::Cancelled | SaveStageError::Failed(_))) => {}
            Ok(Ok(prepared)) => self.discard_prepared_save(prepared),
            Ok(Err(SaveStageError::CleanupFailed(_))) | Err(_) => {
                self.mark_fatal("the save staging worker did not cleanly cancel");
                self.finish_deferred_editor_completion(Some(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the cancelled save partial could not be cleaned up",
                )));
                return;
            }
        }
        self.finish_deferred_editor_completion(None);
    }

    fn request_save_cancel(stage: Option<&SaveStage>) {
        if let Some(SaveStage::Writing(worker)) = stage {
            worker.cancel.store(true, Ordering::Release);
        }
    }

    fn discard_prepared_save(&mut self, prepared: PreparedSave) {
        if prepared.discard().is_err() {
            self.mark_fatal("a cancelled save partial could not be removed");
        }
    }

    fn mark_backend_healthy(&mut self, backend: CaptureBackend) {
        *backend_health_mut(&mut self.backend_health, backend) = BackendHealthState::Healthy;
        if let Some(report) = self.report.clone() {
            self.install_report(report);
        }
    }

    fn mark_backend_failure(&mut self, backend: CaptureBackend, error: &WlrCaptureError) {
        if backend_failure_trips_circuit(error) {
            *backend_health_mut(&mut self.backend_health, backend) =
                BackendHealthState::Unhealthy {
                    reason: "the last compositor transaction failed".to_owned(),
                };
        }
    }

    fn drain_editor_events(&mut self) {
        loop {
            let event = match self.editor.as_ref() {
                Some(active) => active.handle.try_event().unwrap_or_default(),
                None => return,
            };
            let Some(event) = event else {
                return;
            };
            self.on_editor_event(event);
            if self.editor.is_none() {
                return;
            }
        }
    }

    fn on_editor_event(&mut self, event: EditorEvent) {
        match event {
            EditorEvent::Mapped { .. } => {
                self.fail_active(ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the editor reported its mapping barrier more than once",
                ));
            }
            EditorEvent::NoRegionInstructionShown | EditorEvent::FinalizationFailed { .. } => {}
            EditorEvent::FinalizeRequested {
                request_id,
                action,
                save_path,
                exports,
            } => {
                let lease_claimed = self
                    .editor
                    .as_ref()
                    .is_some_and(|active| active.handle.try_claim_finalization(request_id));
                if lease_claimed {
                    let mut exports = VecDeque::from(exports);
                    let Some(export) = exports.pop_front() else {
                        self.fail_active(ApiError::new(
                            ApiErrorCode::InternalInvariant,
                            "the export batch was empty",
                        ));
                        return;
                    };
                    if action.separate_regions()
                        && let Some(active) = self.editor.as_mut()
                    {
                        active.batch = Some(BatchFinalization {
                            action: action.combined_action(),
                            total: exports.len() + 1,
                            remaining: exports,
                            completed: 0,
                        });
                    }
                    self.begin_finalization(
                        request_id,
                        action.combined_action(),
                        save_path,
                        &export,
                    );
                }
            }
        }
    }

    fn begin_finalization(
        &mut self,
        editor_request_id: u64,
        action: EditorFinalizeAction,
        save_path: Option<PathBuf>,
        export: &FinalizedExport,
    ) {
        let Some(active) = self.editor.as_ref() else {
            return;
        };
        let session_id = active.session_id;
        if active.pending.is_some() || active.terminal.is_some() {
            self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "the editor requested overlapping terminal actions",
            ));
            return;
        }
        let continuing = active
            .batch
            .as_ref()
            .is_some_and(|batch| batch.completed > 0);
        if !continuing && let Err(error) = self.machine.begin_finalization(session_id) {
            self.fail_active(ApiError::from(error));
            return;
        }
        match action {
            EditorFinalizeAction::Copy => {
                let prepared = validate_png_payload(&export.png, &active.config).and_then(|()| {
                    required_export_reservation(
                        export.png_memory_reservation(),
                        &self.image_memory,
                        u64::try_from(export.png.len()).unwrap_or(u64::MAX),
                        "PNG",
                    )
                });
                let png_memory = match prepared {
                    Ok(memory) => memory,
                    Err(error) => {
                        self.reject_finalization(editor_request_id, error);
                        return;
                    }
                };
                if !self
                    .editor
                    .as_ref()
                    .is_some_and(|active| active.handle.try_commit_finalization(editor_request_id))
                {
                    return;
                }
                let result = self
                    .clipboard
                    .as_ref()
                    .ok_or_else(|| {
                        ApiError::new(
                            ApiErrorCode::ClipboardUnavailable,
                            "the Wayland clipboard service is unavailable",
                        )
                    })
                    .and_then(|clipboard| {
                        if clipboard.status().backend == Some(ClipboardBackend::CoreDataDevice) {
                            let request = clipboard
                                .prepare_core_png_budgeted(Arc::clone(&export.png), png_memory)
                                .map_err(|error| clipboard_api_error(&error))?;
                            let clipboard_request_id = request.request_id();
                            self.editor
                                .as_ref()
                                .expect("core clipboard claim belongs to the active editor")
                                .handle
                                .claim_core_clipboard(editor_request_id, request)
                                .map_err(editor_command_api_error)?;
                            Ok(clipboard_request_id)
                        } else {
                            clipboard
                                .claim_png_budgeted(Arc::clone(&export.png), png_memory)
                                .map_err(|error| clipboard_api_error(&error))
                        }
                    });
                match result {
                    Ok(clipboard_request_id) => {
                        if let Some(active) = self.editor.as_mut() {
                            active.pending = Some(PendingFinalization::Clipboard {
                                editor_request_id,
                                clipboard_request_id,
                                deadline: Instant::now() + FINALIZATION_DEADLINE,
                            });
                        }
                    }
                    Err(error) => {
                        self.rollback_committed_finalization(editor_request_id, error);
                    }
                }
            }
            EditorFinalizeAction::Save => {
                let config = self
                    .editor
                    .as_ref()
                    .expect("active editor remains installed")
                    .config
                    .clone();
                let result = validate_png_payload(&export.png, &config)
                    .and_then(|()| {
                        required_export_reservation(
                            export.png_memory_reservation(),
                            &self.image_memory,
                            u64::try_from(export.png.len()).unwrap_or(u64::MAX),
                            "PNG",
                        )
                    })
                    .and_then(|png_memory| {
                        spawn_save_stage(
                            Arc::clone(&export.png),
                            png_memory,
                            config,
                            save_path,
                            self.owner_wake.clone(),
                        )
                    });
                match result {
                    Ok(worker) => {
                        if let Some(active) = self.editor.as_mut() {
                            active.pending = Some(PendingFinalization::Save {
                                editor_request_id,
                                deadline: Instant::now() + FINALIZATION_DEADLINE,
                            });
                            active.save_stage = Some(SaveStage::Writing(worker));
                        }
                    }
                    Err(error) => self.reject_finalization(editor_request_id, error),
                }
            }
            EditorFinalizeAction::SendToPantry => {
                if !active.config.pantry.enable {
                    self.reject_finalization(
                        editor_request_id,
                        ApiError::new(
                            ApiErrorCode::PantryUnavailable,
                            "Pantry integration is disabled",
                        ),
                    );
                    return;
                }
                if !active.handle.try_commit_finalization(editor_request_id) {
                    return;
                }
                let transfer = cookie_cutter_daemon::pantry::Transfer::image(
                    &active.config.pantry,
                    export,
                    self.image_memory.clone(),
                    self.owner_wake.clone(),
                );
                match transfer {
                    Ok(transfer) => {
                        let active = self
                            .editor
                            .as_mut()
                            .expect("active editor remains installed");
                        active.pantry_transfer = Some(transfer);
                        active.pending = Some(PendingFinalization::Pantry {
                            editor_request_id,
                            deadline: Instant::now() + FINALIZATION_DEADLINE,
                        });
                    }
                    Err(error) => self.rollback_committed_finalization(
                        editor_request_id,
                        ApiError::new(ApiErrorCode::PantryUnavailable, error),
                    ),
                }
            }
            EditorFinalizeAction::Pin => {
                if !active.handle.try_commit_finalization(editor_request_id) {
                    return;
                }
                let output = pin_output(
                    export,
                    &active.outputs,
                    active.imported_image_target.as_deref(),
                );
                // Screenshot export bounds are global logical coordinates,
                // including padding. Imported images use source-pixel coordinates
                // and retain Rolling Pin's centering on their selected output.
                let position = active
                    .imported_image_target
                    .is_none()
                    .then_some(export.plan.bounds_gls.min);
                let transfer = cookie_cutter_daemon::rolling_pin::Transfer::image(
                    &active.config.rolling_pin,
                    export,
                    output,
                    position,
                    self.owner_wake.clone(),
                );
                match transfer {
                    Ok(transfer) => {
                        let active = self
                            .editor
                            .as_mut()
                            .expect("active editor remains installed");
                        active.rolling_pin_transfer = Some(transfer);
                        active.pending = Some(PendingFinalization::Pin {
                            editor_request_id,
                            deadline: Instant::now() + FINALIZATION_DEADLINE,
                        });
                    }
                    Err(error) => self.rollback_committed_finalization(
                        editor_request_id,
                        ApiError::new(ApiErrorCode::OverlayFailed, error),
                    ),
                }
            }
            EditorFinalizeAction::SaveRegions
            | EditorFinalizeAction::PinRegions
            | EditorFinalizeAction::SendRegionsToPantry => {
                unreachable!("batch actions are normalized before destination dispatch")
            }
        }
    }

    fn advance_save_stage(&mut self) {
        let Some(PendingFinalization::Save {
            editor_request_id, ..
        }) = self.editor.as_ref().and_then(|active| active.pending)
        else {
            return;
        };

        let stage = self
            .editor
            .as_mut()
            .and_then(|active| active.save_stage.take());
        let Some(stage) = stage else {
            self.reject_finalization(
                editor_request_id,
                ApiError::new(
                    ApiErrorCode::InternalInvariant,
                    "the save worker state was lost",
                ),
            );
            return;
        };
        match stage {
            SaveStage::Writing(worker) if !worker.is_finished() => {
                if let Some(active) = self.editor.as_mut() {
                    active.save_stage = Some(SaveStage::Writing(worker));
                }
            }
            SaveStage::Writing(worker) => match worker.thread.join() {
                Ok(Ok(prepared)) => {
                    // Keep publication as a separate owner-loop turn. IPC
                    // cancellation and process signals are observed before
                    // the destination name can become visible.
                    if let Some(active) = self.editor.as_mut() {
                        active.save_stage = Some(SaveStage::Ready(prepared));
                    }
                }
                Ok(Err(SaveStageError::Failed(error) | SaveStageError::CleanupFailed(error))) => {
                    self.reject_finalization(editor_request_id, error);
                }
                Ok(Err(SaveStageError::Cancelled)) => self.reject_finalization(
                    editor_request_id,
                    ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "save staging was cancelled unexpectedly",
                    ),
                ),
                Err(_) => self.reject_finalization(
                    editor_request_id,
                    ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "the save staging worker stopped unexpectedly",
                    ),
                ),
            },
            SaveStage::Ready(prepared) => {
                // The completion lease is the save linearization point. If
                // local cancellation won, discard the still-private staged
                // inode; no destination name has been published.
                if !self.try_commit_destination(editor_request_id) {
                    self.discard_prepared_save(prepared);
                    return;
                }
                match prepared.publish() {
                    Ok(receipt) => {
                        for warning in receipt.warnings {
                            eprintln!(
                                "cookie-cutterd: saved image committed with {:?} warning",
                                warning.kind
                            );
                        }
                        self.complete_committed_finalization(
                            editor_request_id,
                            CaptureTerminalEvent::Saved,
                        );
                    }
                    Err(error) => {
                        self.rollback_committed_finalization(
                            editor_request_id,
                            error.to_api_error(),
                        );
                    }
                }
            }
        }
    }

    fn advance_pantry_transfer(&mut self) {
        let Some(PendingFinalization::Pantry {
            editor_request_id, ..
        }) = self.editor.as_ref().and_then(|active| active.pending)
        else {
            return;
        };
        let result = self
            .editor
            .as_mut()
            .and_then(|active| active.pantry_transfer.as_mut())
            .and_then(cookie_cutter_daemon::pantry::Transfer::poll);
        match result {
            Some(Ok(())) => {
                self.accept_finalization(editor_request_id, CaptureTerminalEvent::SentToPantry);
            }
            Some(Err(error)) => self.rollback_committed_finalization(
                editor_request_id,
                ApiError::new(ApiErrorCode::PantryUnavailable, error),
            ),
            None => {}
        }
    }

    fn advance_rolling_pin_transfer(&mut self) {
        let Some(PendingFinalization::Pin {
            editor_request_id, ..
        }) = self.editor.as_ref().and_then(|active| active.pending)
        else {
            return;
        };
        let result = self
            .editor
            .as_mut()
            .and_then(|active| active.rolling_pin_transfer.as_mut())
            .and_then(cookie_cutter_daemon::rolling_pin::Transfer::poll);
        match result {
            Some(Ok(pin_id)) => {
                self.accept_finalization(
                    editor_request_id,
                    CaptureTerminalEvent::Pinned { pin_id },
                );
            }
            Some(Err(error)) => self.rollback_committed_finalization(
                editor_request_id,
                ApiError::new(ApiErrorCode::OverlayFailed, error),
            ),
            None => {}
        }
    }

    fn rollback_committed_finalization(&mut self, editor_request_id: u64, error: ApiError) {
        let outcome =
            self.editor
                .as_ref()
                .map_or(FinalizationRollbackOutcome::Rejected, |active| {
                    active
                        .handle
                        .rollback_committed_finalization(editor_request_id)
                });
        match outcome {
            FinalizationRollbackOutcome::RetryAvailable => {
                self.reject_finalization(editor_request_id, error);
            }
            FinalizationRollbackOutcome::CancellationWon => {
                if let Some(active) = self.editor.as_mut() {
                    active.pending = None;
                    active.save_stage = None;
                    active.pantry_transfer = None;
                    active.rolling_pin_transfer = None;
                    let _ = active.handle.cancel();
                }
            }
            FinalizationRollbackOutcome::Rejected => self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "the failed destination publication no longer matched its editor request",
            )),
        }
    }

    fn accept_finalization(&mut self, editor_request_id: u64, terminal: CaptureTerminalEvent) {
        let Some(pending) = self.editor.as_ref().and_then(|active| active.pending) else {
            return;
        };
        if pending.editor_request_id() != editor_request_id {
            self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "destination completion did not match the pending editor request",
            ));
            return;
        }
        if Instant::now() >= pending.deadline() {
            let error = pending_timeout_error(pending);
            self.abandon_pending_finalization(pending, error);
            return;
        }
        self.complete_committed_finalization(editor_request_id, terminal);
    }

    fn try_commit_destination(&mut self, editor_request_id: u64) -> bool {
        let Some(pending) = self.editor.as_ref().and_then(|active| active.pending) else {
            return false;
        };
        if pending.editor_request_id() != editor_request_id {
            self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "destination completion did not match the pending editor request",
            ));
            return false;
        }
        if Instant::now() >= pending.deadline() {
            let error = pending_timeout_error(pending);
            self.abandon_pending_finalization(pending, error);
            return false;
        }
        let committed = self
            .editor
            .as_ref()
            .is_some_and(|active| active.handle.try_commit_finalization(editor_request_id));
        if committed {
            return true;
        }

        // Local Escape/cancel won the atomic lease. Remove the just-completed
        // clipboard or pin destination and leave the editor thread to report
        // its cancellation. Save reaches this path while still private.
        let save_stage = if let Some(active) = self.editor.as_mut() {
            active.pending = None;
            active.save_stage.take()
        } else {
            None
        };
        Self::request_save_cancel(save_stage.as_ref());
        self.start_save_teardown(save_stage);
        self.cleanup_pending(Some(pending));
        false
    }

    fn complete_committed_finalization(
        &mut self,
        editor_request_id: u64,
        terminal: CaptureTerminalEvent,
    ) {
        if let Some(transfer) = self
            .editor
            .as_mut()
            .and_then(|active| active.rolling_pin_transfer.as_mut())
        {
            transfer.accept();
        }
        let next = self.editor.as_mut().and_then(|active| {
            let batch = active.batch.as_mut()?;
            batch.completed += 1;
            batch
                .remaining
                .pop_front()
                .map(|export| (batch.action, export))
        });
        if let Some((action, export)) = next {
            let active = self.editor.as_mut().expect("batch editor is active");
            active.pending = None;
            active.save_stage = None;
            active.pantry_transfer = None;
            active.rolling_pin_transfer = None;
            if active.handle.continue_batch_finalization(editor_request_id) {
                self.begin_finalization(editor_request_id, action, None, &export);
            } else {
                active.batch = None;
                let _ = active.handle.cancel();
            }
            return;
        }
        if let Some(active) = self.editor.as_mut() {
            active.batch = None;
        }
        match &terminal {
            CaptureTerminalEvent::Copied => {
                self.notify_editor_success(DesktopNotificationKind::Copied);
            }
            CaptureTerminalEvent::Saved => {
                self.notify_editor_success(DesktopNotificationKind::Saved);
            }
            CaptureTerminalEvent::Cancelled
            | CaptureTerminalEvent::SentToPantry
            | CaptureTerminalEvent::Pinned { .. }
            | CaptureTerminalEvent::Failed { .. } => {}
        }
        if let Some(active) = self.editor.as_mut() {
            // The destination operation is already committed. Record that fact
            // before acknowledging the editor so an acknowledgement-channel
            // failure cannot be misreported as a retryable destination failure.
            active.pending = None;
            active.save_stage = None;
            active.pantry_transfer = None;
            active.rolling_pin_transfer = None;
            active.terminal = Some(terminal);
        }
        let result = self.send_editor_success_ack(editor_request_id);
        if result.is_err() {
            self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "could not acknowledge the completed editor action",
            ));
        }
    }

    fn reject_finalization(&mut self, editor_request_id: u64, mut error: ApiError) {
        if let Some(batch) = self.editor.as_mut().and_then(|active| active.batch.take()) {
            error.message = format!(
                "{} of {} region images completed. {}",
                batch.completed, batch.total, error.message
            );
        }
        let session_id = match self.editor.as_ref() {
            Some(active) => active.session_id,
            None => return,
        };
        let result = self.send_editor_failure_ack(editor_request_id, &error.message);
        if result.is_err() {
            self.fail_active(ApiError::new(
                ApiErrorCode::InternalInvariant,
                "could not return the editor to its interactive state",
            ));
            return;
        }
        if let Err(state_error) = self.machine.finalization_failed(session_id, error) {
            self.fail_active(ApiError::from(state_error));
            return;
        }
        if let Some(active) = self.editor.as_mut() {
            active.pending = None;
            active.save_stage = None;
            active.pantry_transfer = None;
            active.rolling_pin_transfer = None;
        }
    }

    fn send_editor_success_ack(&self, request_id: u64) -> Result<(), EditorCommandError> {
        let deadline = Instant::now() + EDITOR_ACK_DEADLINE;
        loop {
            let result = self
                .editor
                .as_ref()
                .expect("terminal action belongs to an active editor")
                .handle
                .finalize_succeeded(request_id);
            match result {
                Err(EditorCommandError::Busy) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }

    fn send_editor_failure_ack(
        &self,
        request_id: u64,
        reason: &str,
    ) -> Result<(), EditorCommandError> {
        let deadline = Instant::now() + EDITOR_ACK_DEADLINE;
        loop {
            let result = self
                .editor
                .as_ref()
                .expect("rejection belongs to an active editor")
                .handle
                .finalize_failed(request_id, reason);
            match result {
                Err(EditorCommandError::Busy) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }

    fn drain_clipboard_events(&mut self) {
        if self
            .clipboard
            .as_ref()
            .is_some_and(|clipboard| clipboard.status().ever_ready)
        {
            self.clipboard_ready = true;
        }
        let mut stopped = false;
        loop {
            let event = match self.clipboard.as_ref() {
                Some(clipboard) => clipboard.try_event(),
                None => return,
            };
            let Some(event) = event else {
                break;
            };
            match event {
                ClipboardEvent::Claimed { request_id, .. } => {
                    let pending = self.editor.as_ref().and_then(|active| active.pending);
                    if let Some(PendingFinalization::Clipboard {
                        editor_request_id,
                        clipboard_request_id,
                        ..
                    }) = pending
                        && clipboard_request_id == request_id
                    {
                        self.accept_finalization(editor_request_id, CaptureTerminalEvent::Copied);
                    }
                }
                ClipboardEvent::Failure {
                    request_id,
                    failure,
                    ..
                } => {
                    if request_id.is_none() {
                        eprintln!("cookie-cutterd: clipboard service failure: {failure:?}");
                    }
                    let pending = self.editor.as_ref().and_then(|active| active.pending);
                    if let Some(
                        pending @ PendingFinalization::Clipboard {
                            clipboard_request_id,
                            ..
                        },
                    ) = pending
                        && request_id == Some(clipboard_request_id)
                    {
                        self.abandon_pending_finalization(
                            pending,
                            ApiError::new(
                                ApiErrorCode::ClipboardUnavailable,
                                "the Wayland clipboard claim failed",
                            ),
                        );
                    }
                }
                ClipboardEvent::Cancelled { request_id, .. } => {
                    let pending = self.editor.as_ref().and_then(|active| active.pending);
                    if let Some(
                        pending @ PendingFinalization::Clipboard {
                            clipboard_request_id,
                            ..
                        },
                    ) = pending
                        && clipboard_request_id == request_id
                    {
                        self.abandon_pending_finalization(
                            pending,
                            ApiError::new(
                                ApiErrorCode::ClipboardUnavailable,
                                "the Wayland clipboard claim was cancelled",
                            ),
                        );
                    }
                }
                ClipboardEvent::Stopped => stopped = true,
                ClipboardEvent::BackendReady { backend } => {
                    self.clipboard_ready = true;
                    eprintln!("cookie-cutterd: clipboard service ready ({backend:?})");
                }
                ClipboardEvent::Cleared { .. } | ClipboardEvent::TransferCompleted { .. } => {}
            }
        }
        if stopped {
            if let Some(pending @ PendingFinalization::Clipboard { .. }) =
                self.editor.as_ref().and_then(|active| active.pending)
            {
                self.abandon_pending_finalization(
                    pending,
                    ApiError::new(
                        ApiErrorCode::ClipboardUnavailable,
                        "the Wayland clipboard service stopped",
                    ),
                );
            }
            // Recoverable setup failures remain inside the running worker.
            // A stopped worker (including a startup panic) needs supervision.
            self.mark_fatal("the clipboard connection stopped unexpectedly");
            self.clipboard = None;
            self.clipboard_ready = false;
        }
    }

    fn reconcile_clipboard_status(&mut self) {
        let Some((status, worker_finished)) = self
            .clipboard
            .as_ref()
            .map(|clipboard| (clipboard.status(), clipboard.is_finished()))
        else {
            return;
        };
        if status.ever_ready {
            self.clipboard_ready = true;
        }

        if worker_finished
            || matches!(
                status.lifecycle,
                ClipboardLifecycle::Failed | ClipboardLifecycle::Stopped
            )
        {
            if let Some(pending @ PendingFinalization::Clipboard { .. }) =
                self.editor.as_ref().and_then(|active| active.pending)
            {
                self.abandon_pending_finalization(
                    pending,
                    ApiError::new(
                        ApiErrorCode::ClipboardUnavailable,
                        "the Wayland clipboard service is unavailable",
                    ),
                );
            }
            eprintln!(
                "cookie-cutterd: clipboard worker terminated (last failure: {:?})",
                status.last_failure
            );
            self.mark_fatal("the clipboard connection stopped unexpectedly");
            self.clipboard = None;
            self.clipboard_ready = false;

            return;
        }

        let Some(PendingFinalization::Clipboard {
            editor_request_id,
            clipboard_request_id,
            ..
        }) = self.editor.as_ref().and_then(|active| active.pending)
        else {
            return;
        };
        if status.claimed && status.request_id == Some(clipboard_request_id) {
            self.accept_finalization(editor_request_id, CaptureTerminalEvent::Copied);
        }
    }

    fn expire_pending_finalization(&mut self) {
        let Some(pending) = self.editor.as_ref().and_then(|active| active.pending) else {
            return;
        };
        if Instant::now() < pending.deadline() {
            return;
        }
        let error = pending_timeout_error(pending);
        self.abandon_pending_finalization(pending, error);
    }

    fn abandon_pending_finalization(&mut self, pending: PendingFinalization, error: ApiError) {
        let destination_was_committed = matches!(
            pending,
            PendingFinalization::Clipboard { .. }
                | PendingFinalization::Pin { .. }
                | PendingFinalization::Pantry { .. }
        );
        let save_stage = if let Some(active) = self.editor.as_mut() {
            active.pending = None;
            active.save_stage.take()
        } else {
            None
        };
        self.start_save_teardown(save_stage);
        self.cleanup_pending(Some(pending));
        if destination_was_committed {
            self.rollback_committed_finalization(pending.editor_request_id(), error);
        } else {
            self.reject_finalization(pending.editor_request_id(), error);
        }
    }

    fn finish_editor_if_ready(&mut self) {
        let finished = self
            .editor
            .as_ref()
            .is_some_and(|active| active.handle.is_finished());
        if !finished {
            return;
        }
        let mut active = self.editor.take().expect("finished editor was present");
        let result = active
            .handle
            .try_finish()
            .expect("finished editor yields a terminal result");
        self.finish_active(active, result);
    }

    fn finish_active(
        &mut self,
        mut active: ActiveEditor,
        result: Result<EditorOutcome, cookie_cutter_daemon::EditorRuntimeError>,
    ) {
        let wait_for_save_cleanup = matches!(active.save_stage, Some(SaveStage::Writing(_)));
        self.start_save_teardown(active.save_stage.take());
        let forced_failure = active.shutdown_failure.take();
        let terminal = if let Some(error) = forced_failure
            && active.terminal.is_none()
        {
            if let Err(runtime_error) = result {
                let runtime_error = runtime_error.to_api_error();
                self.observe_fatal_api_error(&runtime_error);
            }
            self.cleanup_pending(active.pending);
            let _ = self
                .machine
                .session_failed(active.session_id, error.clone());
            CaptureTerminalEvent::Failed { error }
        } else {
            match result {
                Ok(EditorOutcome::Cancelled { .. }) if active.terminal.is_some() => {
                    let terminal = active.terminal.take().expect("checked terminal");
                    if let Err(error) = self.finish_terminal_state(active.session_id, &terminal) {
                        CaptureTerminalEvent::Failed { error }
                    } else {
                        terminal
                    }
                }
                Ok(EditorOutcome::Cancelled { .. }) => {
                    self.cleanup_pending(active.pending);
                    match self.machine.cancel(Some(active.session_id)) {
                        Ok(_) => CaptureTerminalEvent::Cancelled,
                        Err(error) => CaptureTerminalEvent::Failed {
                            error: ApiError::from(error),
                        },
                    }
                }
                Ok(EditorOutcome::Finalize { .. }) => {
                    if let Some(terminal) = active.terminal.take() {
                        if let Err(error) = self.finish_terminal_state(active.session_id, &terminal)
                        {
                            CaptureTerminalEvent::Failed { error }
                        } else {
                            terminal
                        }
                    } else {
                        let error = ApiError::new(
                            ApiErrorCode::InternalInvariant,
                            "the editor finalized without a completed terminal action",
                        );
                        let _ = self
                            .machine
                            .session_failed(active.session_id, error.clone());
                        CaptureTerminalEvent::Failed { error }
                    }
                }
                Err(error) if active.terminal.is_some() => {
                    // The destination operation is already committed and remains
                    // successful, but a teardown/runtime failure still makes the
                    // Wayland process state unsafe for another session.
                    let api_error = error.to_api_error();
                    self.observe_fatal_api_error(&api_error);
                    self.mark_fatal(
                        "the editor failed while tearing down after a committed action",
                    );
                    let terminal = active.terminal.take().expect("checked terminal");
                    if let Err(error) = self.finish_terminal_state(active.session_id, &terminal) {
                        CaptureTerminalEvent::Failed { error }
                    } else {
                        terminal
                    }
                }
                Err(error) => {
                    self.cleanup_pending(active.pending);
                    let error = error.to_api_error();
                    self.observe_fatal_api_error(&error);
                    let _ = self
                        .machine
                        .session_failed(active.session_id, error.clone());
                    CaptureTerminalEvent::Failed { error }
                }
            }
        };
        self.queue_or_send_editor_completion(
            DeferredEditorCompletion {
                session_id: active.session_id,
                waiter: active.waiter.take(),
                cancel_reply: active.cancel_reply.take(),
                terminal,
            },
            wait_for_save_cleanup,
        );
    }

    fn fail_active(&mut self, error: ApiError) {
        let Some(mut active) = self.editor.take() else {
            return;
        };
        let save_stage = active.save_stage.take();
        let wait_for_save_cleanup = matches!(save_stage, Some(SaveStage::Writing(_)));
        Self::request_save_cancel(save_stage.as_ref());
        let _ = active.handle.cancel();
        let finish_result = active.handle.finish();
        // Never keep an input-blocking surface mapped while waiting for file
        // staging to stop. The worker was signalled above; join it only after
        // the editor teardown barrier has completed.
        self.start_save_teardown(save_stage);
        self.cleanup_pending(active.pending);
        self.observe_fatal_api_error(&error);
        self.mark_fatal("the active editor entered an inconsistent terminal state");
        if let Err(finish_error) = finish_result {
            let finish_error = finish_error.to_api_error();
            self.observe_fatal_api_error(&finish_error);
            self.mark_fatal("the failed editor could not confirm overlay teardown");
        }
        let terminal = if let Some(terminal) = active.terminal.take() {
            if let Err(error) = self.finish_terminal_state(active.session_id, &terminal) {
                CaptureTerminalEvent::Failed { error }
            } else {
                terminal
            }
        } else {
            let _ = self
                .machine
                .session_failed(active.session_id, error.clone());
            CaptureTerminalEvent::Failed { error }
        };
        self.queue_or_send_editor_completion(
            DeferredEditorCompletion {
                session_id: active.session_id,
                waiter: active.waiter.take(),
                cancel_reply: active.cancel_reply.take(),
                terminal,
            },
            wait_for_save_cleanup,
        );
    }

    fn queue_or_send_editor_completion(
        &mut self,
        completion: DeferredEditorCompletion,
        wait_for_save_cleanup: bool,
    ) {
        if wait_for_save_cleanup && self.save_teardown.is_some() {
            if self
                .deferred_editor_completion
                .replace(completion)
                .is_some()
            {
                self.mark_fatal("overlapping editor cleanup completions were retained");
            }
            return;
        }
        self.send_editor_completion(completion);
    }

    fn finish_deferred_editor_completion(&mut self, cleanup_error: Option<ApiError>) {
        let Some(mut completion) = self.deferred_editor_completion.take() else {
            return;
        };
        if let Some(error) = cleanup_error {
            completion.terminal = CaptureTerminalEvent::Failed { error };
        }
        self.send_editor_completion(completion);
    }

    fn send_editor_completion(&self, mut completion: DeferredEditorCompletion) {
        let cancel_terminal = completion.terminal.clone();
        send_waiter(
            completion.waiter.take(),
            completion.session_id,
            self.machine.state(),
            completion.terminal,
        );
        send_cancel_terminal(
            completion.cancel_reply.take(),
            completion.session_id,
            self.machine.state(),
            &cancel_terminal,
        );
    }

    fn cleanup_pending(&mut self, pending: Option<PendingFinalization>) {
        match pending {
            Some(PendingFinalization::Clipboard {
                clipboard_request_id,
                ..
            }) => self.rollback_clipboard_claim(clipboard_request_id),
            Some(PendingFinalization::Pin { .. }) => {
                if let Some(active) = self.editor.as_mut() {
                    active.rolling_pin_transfer = None;
                }
            }
            Some(PendingFinalization::Pantry { .. }) => {
                if let Some(active) = self.editor.as_mut() {
                    active.pantry_transfer = None;
                    active.rolling_pin_transfer = None;
                }
            }
            Some(PendingFinalization::Save { .. }) | None => {}
        }
    }

    /// Compensates an in-flight clipboard publish and does not return until
    /// the cancellation command has crossed the Wayland flush boundary. If
    /// that acknowledgement cannot be proven, tearing down the dedicated
    /// connection clears every selection owned by this service before the
    /// capture cancellation is reported to IPC clients.
    fn rollback_clipboard_claim(&mut self, request_id: u64) {
        let submit_result = self
            .clipboard
            .as_ref()
            .map(|clipboard| clipboard.cancel_claim(request_id));
        if !matches!(submit_result, Some(Ok(()))) {
            self.stop_clipboard_fail_closed("could not queue clipboard rollback");
            return;
        }

        let deadline = Instant::now() + ROLLBACK_DEADLINE;
        loop {
            let Some(clipboard) = self.clipboard.as_ref() else {
                return;
            };
            let status = clipboard.status();
            if status.last_rollback_request_id == Some(request_id) {
                return;
            }
            if matches!(
                status.lifecycle,
                ClipboardLifecycle::Failed | ClipboardLifecycle::Stopped
            ) {
                self.stop_clipboard_fail_closed("clipboard rollback connection stopped");
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.stop_clipboard_fail_closed("clipboard rollback timed out");
                return;
            }
            let event = clipboard.recv_event_timeout(remaining.min(ROLLBACK_POLL_INTERVAL));
            match event {
                Some(ClipboardEvent::BackendReady { .. }) => self.clipboard_ready = true,
                Some(ClipboardEvent::Cancelled {
                    request_id: cancelled,
                    ..
                }) if cancelled == request_id => return,
                Some(ClipboardEvent::Failure {
                    request_id: Some(failed),
                    ..
                }) if failed == request_id => {
                    self.stop_clipboard_fail_closed("clipboard rollback failed");
                    return;
                }
                Some(ClipboardEvent::Stopped) => {
                    self.stop_clipboard_fail_closed("clipboard rollback service stopped");
                    return;
                }
                Some(
                    ClipboardEvent::Claimed { .. }
                    | ClipboardEvent::Cancelled { .. }
                    | ClipboardEvent::Cleared { .. }
                    | ClipboardEvent::TransferCompleted { .. }
                    | ClipboardEvent::Failure { .. },
                )
                | None => {}
            }
        }
    }

    fn stop_clipboard_fail_closed(&mut self, reason: &str) {
        eprintln!("cookie-cutterd: {reason}; closing the clipboard service");
        if let Some(clipboard) = self.clipboard.take() {
            let _ = clipboard.shutdown();
        }

        self.clipboard_ready = false;
        self.mark_fatal("the clipboard connection could not roll back safely");
    }

    fn notify_editor_success(&mut self, kind: DesktopNotificationKind) {
        let config = self
            .editor
            .as_ref()
            .map_or(&self.active_config.notifications, |active| {
                &active.config.notifications
            });
        DesktopNotificationService::try_show(&mut self.notifications, kind, config);
    }

    fn observe_fatal_api_error(&mut self, error: &ApiError) {
        if error.code == ApiErrorCode::WaylandDisconnected {
            self.mark_wayland_disconnected("a Wayland connection was lost");
        }
    }

    fn finish_terminal_state(
        &mut self,
        session_id: Uuid,
        terminal: &CaptureTerminalEvent,
    ) -> Result<(), ApiError> {
        match terminal {
            CaptureTerminalEvent::Failed { error } => self
                .machine
                .session_failed(session_id, error.clone())
                .map_err(ApiError::from),
            CaptureTerminalEvent::Cancelled
            | CaptureTerminalEvent::Copied
            | CaptureTerminalEvent::Saved
            | CaptureTerminalEvent::SentToPantry
            | CaptureTerminalEvent::Pinned { .. } => {
                self.machine.complete(session_id).map_err(ApiError::from)
            }
        }
    }

    fn cancel_capture(
        &mut self,
        requested: Option<Uuid>,
        cancel_reply: Option<PendingCancelReply>,
    ) -> Result<Option<CaptureCancelResult>, ApiError> {
        if let Some(active_id) = self.startup.as_ref().map(|startup| startup.session_id) {
            if requested.is_some_and(|requested| requested != active_id) {
                return Err(ApiError::new(
                    ApiErrorCode::InvalidRequest,
                    "the requested capture session is not active",
                ));
            }
            if matches!(
                self.startup.as_ref().map(|startup| &startup.phase),
                Some(StartupPhase::Mapping { .. })
            ) {
                let startup = self.startup.as_mut().expect("startup identity was read");
                if startup.cancellation_requested {
                    if cancel_reply.is_some() {
                        return Err(ApiError::new(
                            ApiErrorCode::ServerBusy,
                            "capture cancellation is already awaiting overlay teardown",
                        ));
                    }
                    return Ok(None);
                }
                let StartupPhase::Mapping { handle, .. } = &startup.phase else {
                    unreachable!("mapping phase was checked");
                };
                let _ = handle.cancel();
                startup.cancellation_requested = true;
                startup.cancellation_deadline = Some(Instant::now() + ROLLBACK_DEADLINE);
                startup.cancel_reply = cancel_reply;
                return Ok(None);
            }
            let startup = self.startup.take().expect("startup identity was read");
            let ActiveStartup {
                session_id,
                reply,
                phase,
                ..
            } = startup;
            match phase {
                StartupPhase::Capturing { worker } => {
                    self.start_capture_teardown(
                        worker,
                        Some(DeferredCaptureCancel {
                            session_id,
                            start_reply: reply,
                            cancel_reply,
                            failure: None,
                        }),
                    );
                    return Ok(None);
                }
                StartupPhase::Mapping { .. } => unreachable!("mapping cancellation stays active"),
            }
        }
        let Some(active_id) = self.editor.as_ref().map(|active| active.session_id) else {
            let cancelled = self.machine.cancel(requested).map_err(ApiError::from)?;
            return Ok(Some(CaptureCancelResult {
                cancelled: cancelled.is_some(),
                session_id: cancelled,
                state: self.machine.state(),
            }));
        };
        if requested.is_some_and(|requested| requested != active_id) {
            return Err(ApiError::new(
                ApiErrorCode::InvalidRequest,
                "the requested capture session is not active",
            ));
        }
        let active = self
            .editor
            .as_mut()
            .expect("active editor identity was read");
        if active.cancellation_requested {
            if cancel_reply.is_some() {
                return Err(ApiError::new(
                    ApiErrorCode::ServerBusy,
                    "capture cancellation is already awaiting overlay teardown",
                ));
            }
            return Ok(None);
        }
        Self::request_save_cancel(active.save_stage.as_ref());
        let _ = active.handle.cancel();
        active.cancellation_requested = true;
        active.cancellation_deadline = Some(Instant::now() + ROLLBACK_DEADLINE);
        active.cancel_reply = cancel_reply;
        Ok(None)
    }

    fn reload(&mut self) -> Result<ResponseResult, ApiError> {
        let candidate = self.config_loader.load_runtime().map_err(|_| {
            ApiError::new(ApiErrorCode::InvalidConfig, "configuration reload failed")
        })?;
        // Lower the budget before registering new keys. Raising it can wait
        // until registration succeeds, so a rejected reload always rolls back.
        let before = self.image_memory.limit();
        let after = candidate.limits.maximum_image_memory_bytes();
        if after < before {
            self.image_memory
                .try_set_limit(after)
                .map_err(|e| memory_limit_api_error(&e))?;
        }
        if (self.hotkeys.retry_on_reload
            || candidate.global_shortcuts != self.active_config.global_shortcuts)
            && let Err(reason) = self.hotkeys.apply(&candidate, &self.owner_wake)
        {
            if after < before {
                self.image_memory
                    .try_set_limit(before)
                    .map_err(|e| memory_limit_api_error(&e))?;
            }
            return Err(ApiError::new(ApiErrorCode::InvalidConfig, reason));
        }
        if after > before {
            self.image_memory
                .try_set_limit(after)
                .map_err(|e| memory_limit_api_error(&e))?;
        }
        self.active_config = candidate;
        if let Some(report) = self.report.clone() {
            self.install_report(report);
        }
        let generation = self.machine.reload_succeeded();
        Ok(ResponseResult::ConfigReload(ConfigReloadResult {
            reloaded: true,
            config_generation: generation,
        }))
    }

    fn status(&self) -> DaemonStatusResult {
        let clipboard_service = self.clipboard_service_status();
        DaemonStatusResult {
            daemon_version: env!("CARGO_PKG_VERSION").into(),
            protocol: ProtocolRange::default(),
            state: self.machine.state(),
            backend: self.wayland.backend.clone(),
            capabilities: self.wayland.capabilities.clone(),
            clipboard_service,
            capture_hotkeys: self.hotkeys.count,
            hotkey_error: self.hotkeys.error.clone(),
            image_memory: ImageMemoryStatus {
                in_use_bytes: self.image_memory.in_use(),
                high_water_bytes: self.image_memory.high_water(),
                limit_bytes: self.image_memory.limit(),
            },
            active_session_id: self.machine.active_session_id(),
            last_error: self.machine.last_error().cloned().or_else(|| {
                self.fatal_error.as_ref().map(|_| {
                    ApiError::new(
                        ApiErrorCode::InternalInvariant,
                        "the daemon encountered a fatal runtime failure and is stopping",
                    )
                })
            }),
            config_generation: self.machine.config_generation(),
        }
    }

    fn runtime_services_ready(&self) -> bool {
        self.clipboard_service_status().usable
    }

    fn clipboard_service_status(&self) -> RuntimeServiceStatus {
        let Some(clipboard) = self.clipboard.as_ref() else {
            return RuntimeServiceStatus {
                usable: false,
                diagnostic: Some("the clipboard service is unavailable".to_owned()),
            };
        };
        let status = clipboard.status();
        let worker_finished = clipboard.is_finished();
        let usable = !worker_finished
            && status.lifecycle == ClipboardLifecycle::Ready
            && status.backend.is_some();
        RuntimeServiceStatus {
            usable,
            diagnostic: (!usable).then(|| {
                let reason = if worker_finished {
                    "the clipboard service stopped"
                } else {
                    match status.lifecycle {
                        ClipboardLifecycle::Starting => "the clipboard service is still starting",
                        ClipboardLifecycle::Retrying => "the clipboard service is retrying startup",
                        ClipboardLifecycle::Ready => "no supported clipboard backend is active",
                        ClipboardLifecycle::Failed => "the clipboard service failed",
                        ClipboardLifecycle::Stopped => "the clipboard service stopped",
                    }
                };
                status.last_failure.map_or_else(
                    || reason.to_owned(),
                    |failure| format!("{reason}: {failure:?}"),
                )
            }),
        }
    }
}

fn pending_timeout_error(pending: PendingFinalization) -> ApiError {
    match pending {
        PendingFinalization::Clipboard { .. } => ApiError::new(
            ApiErrorCode::ClipboardUnavailable,
            "the Wayland clipboard claim timed out",
        ),
        PendingFinalization::Pin { .. } => ApiError::new(
            ApiErrorCode::OverlayFailed,
            "the compositor did not present the pin in time",
        ),
        PendingFinalization::Save { .. } => ApiError::new(
            ApiErrorCode::RequestTimeout,
            "staging the screenshot save timed out",
        ),
        PendingFinalization::Pantry { .. } => ApiError::new(
            ApiErrorCode::PantryUnavailable,
            "sending the screenshot to Pantry timed out",
        ),
    }
}

#[allow(
    clippy::fn_params_excessive_bools,
    reason = "the pure readiness predicate names each independent safety gate for regression tests"
)]
const fn daemon_ready_for_state(
    no_fatal_error: bool,
    idle: bool,
    lifecycle_active: bool,
    teardown_complete: bool,
    capture_registry_ready: bool,
    runtime_services_ready: bool,
) -> bool {
    no_fatal_error
        && idle
        && lifecycle_active
        && teardown_complete
        && capture_registry_ready
        && runtime_services_ready
}

fn join_capture_worker_after_teardown(
    worker: Option<thread::JoinHandle<()>>,
    deadline_expired: bool,
) -> bool {
    worker.is_some_and(|worker| {
        if deadline_expired && !worker.is_finished() {
            // The capture worker has no destination-publication authority.
            // Dropping this handle is the bounded process-exit fallback; its
            // cancellation token remains set and its result receiver is gone,
            // so stale completion cannot revive daemon state.
            false
        } else {
            worker.join().is_err()
        }
    })
}

fn spawn_capture_worker(
    backend: CaptureBackend,
    image_path: Option<PathBuf>,
    config: Config,
    image_memory: ImageMemoryBudget,
    owner_wake: EventNotifier,
) -> Result<CaptureWorker, ApiError> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let completion_published = Arc::new(AtomicBool::new(false));
    let worker_completion_published = Arc::clone(&completion_published);
    let thread = thread::Builder::new()
        .name("cookie-cutter-capture".to_owned())
        .spawn(move || {
            let _worker_wake = WorkerCompletionWake {
                published: worker_completion_published,
                owner_wake,
            };
            let result = (|| {
                let setup_started = Instant::now();
                let start_window_lookup = || {
                    cookie_cutter_daemon::window_targets::WindowLookup::start_with_limits(
                        config.capture.easy_window_selection,
                        config.capture.easy_window_section_selection,
                        &config.limits,
                    )
                };
                let mut window_lookup = (image_path.is_none() && backend != CaptureBackend::Portal)
                    .then(start_window_lookup)
                    .flatten();
                let timeout = Duration::from_millis(u64::from(config.capture.capture_timeout_ms));
                let deadline = Instant::now() + timeout;
                let _pin_hold = if image_path.is_none() {
                    cookie_cutter_daemon::rolling_pin::CaptureHold::acquire(
                        &config,
                        &worker_cancel,
                        timeout,
                    )
                    .map_err(|error| {
                        CaptureWorkerError::Other(ApiError::new(ApiErrorCode::OverlayFailed, error))
                    })?
                } else {
                    None
                };
                let discovery_timeout = deadline.saturating_duration_since(Instant::now());
                if discovery_timeout.is_zero() {
                    return Err(CaptureWorkerError::Other(ApiError::new(
                        ApiErrorCode::CaptureTimeout,
                        "capture hold exhausted the transaction deadline",
                    )));
                }
                if backend == CaptureBackend::X11 {
                    let mut prepared = cookie_cutter_daemon::capture::prepare_x11(
                        image_path.as_deref(),
                        &config,
                        &image_memory,
                        worker_cancel.as_ref(),
                        deadline,
                    )
                    .map_err(|error| CaptureWorkerError::Other(error.to_api_error()))?;
                    if let Some(mut lookup) = window_lookup {
                        prepared.region_targets =
                            lookup.poll_ready(&prepared.presentations).unwrap_or_default();
                        prepared.region_lookup = Some(Box::new(lookup));
                    }
                    return Ok(prepared);
                }
                let mut discovery = WaylandDiscovery::connect_to_env_cancellable(
                    discovery_timeout,
                    &worker_cancel,
                )
                .map_err(|error| {
                    let (code, message) = match error {
                        cookie_cutter_wayland::DiscoveryError::Cancelled => {
                            (ApiErrorCode::CaptureTimeout, "capture setup was cancelled")
                        }
                        cookie_cutter_wayland::DiscoveryError::Timeout { .. } => {
                            (ApiErrorCode::CaptureTimeout, "capture setup timed out")
                        }
                        _ => (
                            ApiErrorCode::WaylandDisconnected,
                            "the capture worker could not connect to the Wayland compositor",
                        ),
                    };
                    CaptureWorkerError::Other(ApiError::new(code, message))
                })?;
                if worker_cancel.load(Ordering::Acquire) {
                    return Err(CaptureWorkerError::Other(ApiError::new(
                        ApiErrorCode::CaptureTimeout,
                        "capture setup was cancelled",
                    )));
                }
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or_else(|| {
                        CaptureWorkerError::Other(ApiError::new(
                            ApiErrorCode::CaptureTimeout,
                            "capture setup exhausted the transaction deadline",
                        ))
                    })?;
                if let Some(path) = image_path.as_deref() {
                    let snapshot = discovery.snapshot();
                    prepare_imported_image_budgeted_cancellable(
                        backend,
                        path,
                        &snapshot,
                        &config,
                        &image_memory,
                        worker_cancel.as_ref(),
                    )
                    .map_err(|error| CaptureWorkerError::Other(error.to_api_error()))
                } else {
                    let mut prepared = if backend == CaptureBackend::Portal {
                        let before = discovery.snapshot();
                        let path = cookie_cutter_daemon::portal::screenshot(&worker_cancel)
                            .map_err(|error| CaptureWorkerError::Other(error.to_api_error()))?;
                        // Query the current window stack after portal consent so
                        // the geometry represents the captured desktop.
                        window_lookup = start_window_lookup();
                        // Permission can take time. Recheck current metadata before
                        // interpreting the portal's whole-desktop pixel coordinates.
                        let after = WaylandDiscovery::connect_to_env_cancellable(timeout, &worker_cancel)
                            .map_err(|_| CaptureWorkerError::Other(ApiError::new(
                                ApiErrorCode::WaylandDisconnected,
                                "could not recheck display geometry after portal capture",
                            )))?.snapshot();
                        if before.outputs != after.outputs {
                            return Err(CaptureWorkerError::Other(ApiError::new(
                                ApiErrorCode::OutputTopologyChanged,
                                "the display layout changed during screenshot permission",
                            )));
                        }
                        cookie_cutter_daemon::capture::prepare_portal_capture(
                            &path, &before, &config, &image_memory, &worker_cancel,
                        ).map_err(|error| CaptureWorkerError::Other(error.to_api_error()))?
                    } else {
                    let mut options = capture_options(&config);
                    options.timeout = remaining;
                    let capture_started = Instant::now();
                    let discovery_ms = setup_started.elapsed().as_secs_f64() * 1_000.0;
                    let transaction = discovery
                        .capture_all_outputs_cancellable_with_budget(
                            backend,
                            options,
                            &image_memory,
                            &worker_cancel,
                        )
                        .map_err(CaptureWorkerError::Capture)?;
                    eprintln!(
                        "Cookie Cutter capture: discovery_ms={discovery_ms:.1} capture_ms={:.1}",
                        capture_started.elapsed().as_secs_f64() * 1_000.0
                    );
                    prepare_capture_budgeted_cancellable(
                        transaction,
                        &image_memory,
                        worker_cancel.as_ref(),
                    )
                    .map_err(|error| CaptureWorkerError::Other(error.to_api_error()))?
                    };
                    if let Some(mut lookup) = window_lookup {
                        prepared.region_targets = lookup
                            .poll_ready(&prepared.presentations)
                            .unwrap_or_default();
                        prepared.region_lookup = Some(Box::new(lookup));
                    }
                    eprintln!(
                        "Cookie Cutter region targets: windows={} sections={}",
                        prepared
                            .region_targets
                            .iter()
                            .filter(|t| !t.section)
                            .count(),
                        prepared.region_targets.iter().filter(|t| t.section).count()
                    );
                    Ok(prepared)
                }
            })();
            let _ = sender.send(result);
        })
        .map_err(|_| {
            ApiError::new(
                ApiErrorCode::ServerBusy,
                "could not start the isolated capture worker",
            )
        })?;
    Ok(CaptureWorker {
        cancel,
        completion_published,
        result: receiver,
        thread: Some(thread),
    })
}

fn editor_stopped_before_mapping(handle: &mut EditorHandle) -> ApiError {
    match handle.try_finish() {
        Some(Err(error)) => error.to_api_error(),
        Some(Ok(_)) | None => ApiError::new(
            ApiErrorCode::OverlayFailed,
            "the editor stopped before every overlay was presented",
        ),
    }
}

fn send_start_terminal(
    reply: &PendingStartReply,
    session_id: Uuid,
    state: DaemonState,
    terminal: CaptureTerminalEvent,
) {
    let result = ResponseResult::CaptureBegin(CaptureBeginResult {
        session_id,
        state,
        terminal: Some(terminal),
    });
    let _ = reply
        .reply
        .send(Response::success(reply.request_id, result));
}

fn spawn_save_stage(
    png: Arc<[u8]>,
    png_memory: ImageMemoryReservation,
    config: Config,
    save_path: Option<PathBuf>,
    owner_wake: EventNotifier,
) -> Result<SaveStageWorker, ApiError> {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let completion_published = Arc::new(AtomicBool::new(false));
    let worker_completion_published = Arc::clone(&completion_published);
    let thread = thread::Builder::new()
        .name("cookie-cutter-save-stage".to_owned())
        .spawn(move || {
            let _completion_wake = WorkerCompletionWake {
                published: worker_completion_published,
                owner_wake,
            };
            let _png_memory = png_memory;
            stage_png(&png, &config, save_path.as_deref(), &worker_cancel)
        })
        .map_err(|_| {
            ApiError::new(
                ApiErrorCode::InternalInvariant,
                "could not start the private save staging worker",
            )
        })?;
    Ok(SaveStageWorker {
        cancel,
        completion_published,
        thread,
    })
}

fn stage_png(
    png: &[u8],
    config: &Config,
    save_path: Option<&std::path::Path>,
    cancel: &AtomicBool,
) -> Result<PreparedSave, SaveStageError> {
    let target = if let Some(path) = save_path {
        SaveTarget::from_path(path, &config.save)
    } else {
        let roots = XdgSaveRoots::discover()
            .map_err(|error| SaveStageError::Failed(error.to_api_error()))?;
        let timestamp = SaveTimestamp::now_utc()
            .map_err(|error| SaveStageError::Failed(error.to_api_error()))?;
        SaveTarget::from_config(&config.save, &roots, timestamp)
    }
    .map_err(|error| SaveStageError::Failed(error.to_api_error()))?;
    match target.stage_cancellable(png, cancel) {
        Ok(prepared) => Ok(prepared),
        Err(AtomicSaveError::Cancelled) => Err(SaveStageError::Cancelled),
        Err(error @ AtomicSaveError::RemoveTemporary(_)) => {
            Err(SaveStageError::CleanupFailed(error.to_api_error()))
        }
        Err(error) => Err(SaveStageError::Failed(error.to_api_error())),
    }
}

fn validate_png_payload(png: &[u8], config: &Config) -> Result<(), ApiError> {
    let actual = u64::try_from(png.len()).map_err(|_| {
        ApiError::new(
            ApiErrorCode::ResourceLimit,
            "the PNG payload exceeds addressable memory",
        )
    })?;
    if actual > config.limits.maximum_image_memory_bytes() {
        return Err(ApiError::new(
            ApiErrorCode::ResourceLimit,
            "the PNG payload exceeds the configured image-memory limit",
        ));
    }
    Ok(())
}

fn required_export_reservation(
    reservation: Option<ImageMemoryReservation>,
    budget: &ImageMemoryBudget,
    required: u64,
    payload: &'static str,
) -> Result<ImageMemoryReservation, ApiError> {
    let reservation = reservation.ok_or_else(|| {
        ApiError::new(
            ApiErrorCode::InternalInvariant,
            format!("the finalized {payload} has no image-memory reservation"),
        )
    })?;
    if !budget.owns(&reservation) || reservation.bytes() < required {
        return Err(ApiError::new(
            ApiErrorCode::InternalInvariant,
            format!("the finalized {payload} has an invalid image-memory reservation"),
        ));
    }
    Ok(reservation)
}

fn pin_output(
    export: &FinalizedExport,
    outputs: &[OutputGeometry],
    imported: Option<&str>,
) -> Option<String> {
    if let Some(imported) = imported {
        return Some(imported.to_owned());
    }
    let bounds = export.plan.bounds_gls;
    let center = Point::<GlobalLogical>::new(
        bounds.min.x.midpoint(bounds.max.x),
        bounds.min.y.midpoint(bounds.max.y),
    );
    outputs
        .iter()
        .find(|output| output.logical_rect.contains(center))
        .or_else(|| {
            outputs.iter().find(|output| {
                export
                    .plan
                    .intersecting_output_ids
                    .contains(&output.stable_id)
            })
        })
        .map(|output| output.stable_id.clone())
}

fn memory_limit_api_error(error: &MemoryError) -> ApiError {
    let code = match error {
        MemoryError::ResourceLimit { .. } => ApiErrorCode::ResourceLimit,
        MemoryError::InvalidCommand(_) => ApiErrorCode::InternalInvariant,
    };
    ApiError::new(
        code,
        "the reloaded image-memory limit is below live image allocations",
    )
}

fn clipboard_api_error(error: &ClipboardServiceError) -> ApiError {
    let code = match error {
        ClipboardServiceError::PayloadTooLarge { .. }
        | ClipboardServiceError::MemoryBudgetExceeded { .. } => ApiErrorCode::ResourceLimit,
        ClipboardServiceError::InvalidConfig(_) => ApiErrorCode::InvalidConfig,
        ClipboardServiceError::ForeignMemoryReservation
        | ClipboardServiceError::InsufficientMemoryReservation { .. } => {
            ApiErrorCode::InternalInvariant
        }
        _ => ApiErrorCode::ClipboardUnavailable,
    };
    ApiError::new(code, "the Wayland clipboard request could not be queued")
}

fn editor_command_api_error(error: EditorCommandError) -> ApiError {
    let code = match error {
        EditorCommandError::Busy => ApiErrorCode::ServerBusy,
        EditorCommandError::Disconnected => ApiErrorCode::ClipboardUnavailable,
    };
    ApiError::new(code, "the core clipboard claim could not reach the editor")
}

fn send_waiter(
    waiter: Option<PendingWait>,
    session_id: Uuid,
    state: DaemonState,
    terminal: CaptureTerminalEvent,
) {
    if let Some(waiter) = waiter {
        let result = ResponseResult::CaptureBegin(CaptureBeginResult {
            session_id,
            state,
            terminal: Some(terminal),
        });
        let _ = waiter
            .reply
            .send(Response::success(waiter.request_id, result));
    }
}

fn send_cancel_success(
    reply: Option<PendingCancelReply>,
    cancelled: bool,
    session_id: Option<Uuid>,
    state: DaemonState,
) {
    let Some(reply) = reply else {
        return;
    };
    let result = ResponseResult::CaptureCancel(CaptureCancelResult {
        cancelled,
        session_id,
        state,
    });
    let _ = reply
        .reply
        .send(Response::success(reply.request_id, result));
}

fn send_cancel_failure(reply: Option<PendingCancelReply>, error: ApiError) {
    if let Some(reply) = reply {
        let _ = reply.reply.send(Response::failure(reply.request_id, error));
    }
}

fn send_cancel_terminal(
    reply: Option<PendingCancelReply>,
    session_id: Uuid,
    state: DaemonState,
    terminal: &CaptureTerminalEvent,
) {
    match terminal {
        CaptureTerminalEvent::Cancelled => {
            send_cancel_success(reply, true, Some(session_id), state);
        }
        CaptureTerminalEvent::Copied
        | CaptureTerminalEvent::Saved
        | CaptureTerminalEvent::SentToPantry
        | CaptureTerminalEvent::Pinned { .. } => {
            send_cancel_success(reply, false, None, state);
        }
        CaptureTerminalEvent::Failed { error } => {
            send_cancel_failure(reply, error.clone());
        }
    }
}

fn backend_health_mut(
    health: &mut BackendHealth,
    backend: CaptureBackend,
) -> &mut BackendHealthState {
    match backend {
        CaptureBackend::ExtImageCopy => &mut health.ext_image_copy,
        CaptureBackend::WlrScreencopy => &mut health.wlr_screencopy,
        CaptureBackend::X11 => &mut health.x11,
        CaptureBackend::Portal => &mut health.portal,
    }
}

fn backend_failure_trips_circuit(error: &WlrCaptureError) -> bool {
    matches!(
        error,
        WlrCaptureError::BackendUnavailable { .. }
            | WlrCaptureError::FrameFailed { .. }
            | WlrCaptureError::ExtSessionStopped { .. }
            | WlrCaptureError::ExtFrameFailed { .. }
            | WlrCaptureError::ExtConstraintsChanged { .. }
            | WlrCaptureError::Io { .. }
            | WlrCaptureError::Dispatch { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_app_for_wait_test() -> DaemonApp {
        let config = Config::default();
        let mut machine = SessionMachine::default();
        machine.mark_ready().unwrap();
        DaemonApp {
            hotkeys: crate::hotkeys::Hotkeys::default(),
            config_loader: ConfigLoader::from_files(Vec::new(), None),
            active_config: config.clone(),
            machine,
            report: None,
            backend_health: BackendHealth::default(),
            wayland: WaylandStatus::disconnected("test"),
            startup: None,
            capture_teardown: None,
            editor: None,
            parallel_editor_startup: false,
            clipboard: None,
            clipboard_ready: false,
            save_teardown: None,
            deferred_editor_completion: None,
            image_memory: ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes()),
            owner_wake: EventNotifier::default(),
            notifications: None,
            lifecycle: SessionLifecycle::default(),
            fatal_error: None,
        }
    }

    #[test]
    fn enabling_parallel_startup_keeps_idle_event_driven() {
        let mut app = idle_app_for_wait_test();
        app.enable_parallel_editor_startup();
        for _ in 0..4 {
            app.tick();
            assert!(app.startup.is_none());
            assert!(app.editor.is_none());
            assert_eq!(app.owner_wait_timeout(), None);
        }
    }

    #[test]
    fn parallel_startup_does_not_bypass_lock_or_sleep() {
        for sleeping in [false, true] {
            let mut app = idle_app_for_wait_test();
            app.enable_parallel_editor_startup();
            app.lifecycle.locked = !sleeping;
            app.lifecycle.sleeping = sleeping;
            let (reply, _) = mpsc::sync_channel(1);
            let error = app
                .begin_capture(
                    false,
                    None,
                    NotificationOverrides::default(),
                    Uuid::new_v4(),
                    reply,
                )
                .unwrap_err();
            assert_eq!(error.code, ApiErrorCode::CaptureBusy);
            assert!(app.startup.is_none());
        }
    }

    #[test]
    fn shutdown_disables_parallel_startup() {
        let mut app = idle_app_for_wait_test();
        app.enable_parallel_editor_startup();
        app.shutdown(None).unwrap();
        app.tick();
        assert!(!app.parallel_editor_startup);
        assert!(app.startup.is_none());
    }

    #[test]
    fn rollback_failure_before_readiness_requires_supervised_restart() {
        let mut app = idle_app_for_wait_test();
        app.stop_clipboard_fail_closed("startup copy could not be cancelled safely");
        assert!(app.clipboard.is_none());
        assert!(app.take_fatal_error().is_some());
    }

    #[test]
    fn clipboard_startup_retry_keeps_diagnostics_without_owner_polling() {
        const NAME: &str =
            "app::tests::clipboard_startup_retry_keeps_diagnostics_without_owner_polling";
        if std::env::var_os("COOKIE_CUTTER_RETRY_DIAGNOSTIC_CHILD").is_none() {
            let socket = std::env::temp_dir().join(format!(
                "cookie-clipboard-diagnostic-{}-{}",
                std::process::id(),
                Uuid::new_v4(),
            ));
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env("COOKIE_CUTTER_RETRY_DIAGNOSTIC_CHILD", "1")
                .env("WAYLAND_DISPLAY", socket)
                .env_remove("WAYLAND_SOCKET")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let mut app = idle_app_for_wait_test();
        app.clipboard = Some(ClipboardService::spawn(clipboard_config()).unwrap());
        let deadline = Instant::now() + Duration::from_secs(2);
        while app
            .clipboard
            .as_ref()
            .unwrap()
            .status()
            .last_failure
            .is_none()
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        app.tick();
        assert!(app.clipboard.is_some());
        assert!(app.fatal_error.is_none());
        let status = app.clipboard_service_status();
        assert!(!status.usable);
        let reason = status.diagnostic.unwrap();
        assert!(reason.contains("retrying"), "{reason}");
        assert!(reason.contains("Connect"), "{reason}");
        assert_eq!(app.owner_wait_timeout(), None);
        app.shutdown(None).unwrap();
    }

    #[test]
    fn event_only_idle_has_no_periodic_owner_timeout() {
        let app = idle_app_for_wait_test();
        assert_eq!(app.owner_wait_timeout(), None);
    }

    #[test]
    fn notification_overrides_change_only_the_session_config() {
        let mut config = Config::default();
        let original = config.clone();
        apply_notification_overrides(
            &mut config,
            NotificationOverrides {
                enabled: Some(false),
                timeout_ms: Some(7_500),
                copy: NotificationActionOverrides {
                    enabled: Some(true),
                    title: Some(String::new()),
                    body: Some(String::new()),
                    timeout_ms: Some(0),
                },
                save: NotificationActionOverrides {
                    enabled: Some(false),
                    ..NotificationActionOverrides::default()
                },
            },
        )
        .unwrap();
        assert!(!config.notifications.enabled);
        assert_eq!(config.notifications.timeout_ms, 7_500);
        assert_eq!(config.notifications.copy.enabled, Some(true));
        assert_eq!(config.notifications.copy.title.as_deref(), Some(""));
        assert_eq!(config.notifications.copy.body.as_deref(), Some(""));
        assert_eq!(config.notifications.copy.timeout_ms, Some(0));
        assert_eq!(config.notifications.save.enabled, Some(false));
        assert_eq!(original.notifications, Config::default().notifications);

        let error = apply_notification_overrides(
            &mut config,
            NotificationOverrides {
                copy: NotificationActionOverrides {
                    title: Some("{unknown}".to_owned()),
                    ..NotificationActionOverrides::default()
                },
                ..NotificationOverrides::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.code, ApiErrorCode::InvalidRequest);
    }

    #[test]
    fn status_reports_exact_shared_image_memory_accounting() {
        let app = idle_app_for_wait_test();
        let reservation = app.image_memory.try_reserve(4_096).unwrap();

        let memory = app.status().image_memory;
        assert_eq!(memory.in_use_bytes, 4_096);
        assert_eq!(memory.high_water_bytes, 4_096);
        assert_eq!(memory.limit_bytes, app.image_memory.limit());

        drop(reservation);
        assert_eq!(app.image_memory.in_use(), 0);
    }

    #[test]
    fn owner_timeout_uses_the_nearest_deadline_and_saturates_expiry() {
        let now = Instant::now();
        let mut nearest = None;
        retain_nearest_deadline(&mut nearest, now + Duration::from_secs(5));
        retain_nearest_deadline(&mut nearest, now + Duration::from_millis(25));
        retain_nearest_deadline(&mut nearest, now + Duration::from_secs(1));

        assert_eq!(
            deadline_timeout(nearest, now),
            Some(Duration::from_millis(25))
        );
        assert_eq!(
            deadline_timeout(Some(now), now + Duration::from_millis(1)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn worker_completion_is_published_before_the_owner_is_woken() {
        let published = Arc::new(AtomicBool::new(false));
        let callback_published = Arc::new(AtomicBool::new(false));
        let observed_publication = Arc::clone(&published);
        let observed_callback = Arc::clone(&callback_published);
        drop(WorkerCompletionWake {
            published,
            owner_wake: EventNotifier::new(move || {
                observed_callback.store(
                    observed_publication.load(Ordering::Acquire),
                    Ordering::Release,
                );
            }),
        });

        assert!(callback_published.load(Ordering::Acquire));
    }

    #[test]
    fn staged_save_gets_an_immediate_owner_turn_and_can_still_be_cancelled() {
        let directory =
            std::env::temp_dir().join(format!("cookie-cutter-save-wait-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("capture.png");
        let now = Instant::now();
        let deadline = now + FINALIZATION_DEADLINE;
        let prepared = stage_png(
            b"synthetic PNG",
            &Config::default(),
            Some(&path),
            &AtomicBool::new(false),
        )
        .unwrap();
        let stage = SaveStage::Ready(prepared);
        assert_eq!(
            deadline_timeout(Some(stage.owner_deadline(deadline, now)), now),
            Some(Duration::ZERO)
        );
        assert!(!path.exists(), "scheduling must not publish the save");
        let mut app = idle_app_for_wait_test();
        app.start_save_teardown(Some(stage));
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn writing_save_waits_for_worker_notification_without_spinning() {
        let (release, wait) = mpsc::channel();
        let worker = SaveStageWorker {
            cancel: Arc::new(AtomicBool::new(false)),
            completion_published: Arc::new(AtomicBool::new(false)),
            thread: thread::spawn(move || {
                wait.recv().unwrap();
                Err(SaveStageError::Cancelled)
            }),
        };
        let stage = SaveStage::Writing(worker);
        let now = Instant::now();
        let deadline = now + FINALIZATION_DEADLINE;
        assert_eq!(
            deadline_timeout(Some(stage.owner_deadline(deadline, now)), now),
            Some(FINALIZATION_DEADLINE)
        );
        release.send(()).unwrap();
        let SaveStage::Writing(worker) = stage else {
            unreachable!()
        };
        assert!(matches!(
            worker.thread.join().unwrap(),
            Err(SaveStageError::Cancelled)
        ));
    }

    #[test]
    fn transient_user_and_topology_failures_do_not_circuit_break_a_backend() {
        assert!(!backend_failure_trips_circuit(&WlrCaptureError::Timeout {
            timeout_ms: 1_500,
        }));
        assert!(!backend_failure_trips_circuit(
            &WlrCaptureError::TopologyChanged {
                started_generation: 1,
                current_generation: 2,
            }
        ));
        assert!(backend_failure_trips_circuit(
            &WlrCaptureError::FrameFailed {
                output_registry_name: 8,
            }
        ));
    }

    #[test]
    fn png_payload_is_bounded_by_the_active_memory_limit() {
        let mut config = Config::default();
        config.limits.maximum_image_memory_mib = 1;
        assert!(validate_png_payload(&vec![0; 1_024 * 1_024], &config).is_ok());
        let error = validate_png_payload(&vec![0; 1_024 * 1_024 + 1], &config).unwrap_err();
        assert_eq!(error.code, ApiErrorCode::ResourceLimit);
    }

    #[test]
    fn pending_finalization_retains_a_bounded_deadline_and_correlation() {
        let deadline = Instant::now() + Duration::from_secs(1);
        let pending = PendingFinalization::Clipboard {
            editor_request_id: 17,
            clipboard_request_id: 23,
            deadline,
        };
        assert_eq!(pending.editor_request_id(), 17);
        assert_eq!(pending.deadline(), deadline);

        let save = PendingFinalization::Save {
            editor_request_id: 31,
            deadline,
        };
        assert_eq!(save.editor_request_id(), 31);
        assert_eq!(save.deadline(), deadline);
    }

    #[test]
    fn cancelling_startup_completes_the_pending_begin_with_cancelled() {
        let request_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let (reply, response) = mpsc::sync_channel(1);
        send_start_terminal(
            &PendingStartReply {
                request_id,
                reply,
                wait: false,
            },
            session_id,
            DaemonState::Idle,
            CaptureTerminalEvent::Cancelled,
        );
        let response = response.recv().unwrap();
        assert_eq!(response.request_id, request_id);
        assert_eq!(
            response.result,
            Some(ResponseResult::CaptureBegin(CaptureBeginResult {
                session_id,
                state: DaemonState::Idle,
                terminal: Some(CaptureTerminalEvent::Cancelled),
            }))
        );
    }

    #[test]
    fn discarded_capture_startup_cannot_deliver_a_stale_worker_result() {
        let (sender, result) = mpsc::sync_channel(1);
        let phase = StartupPhase::Capturing {
            worker: CaptureWorker {
                cancel: Arc::new(AtomicBool::new(false)),
                completion_published: Arc::new(AtomicBool::new(false)),
                result,
                thread: None,
            },
        };
        drop(phase);
        assert!(
            sender
                .send(Err(CaptureWorkerError::Other(ApiError::new(
                    ApiErrorCode::RequestTimeout,
                    "stale worker result",
                ))))
                .is_err()
        );
    }

    #[test]
    fn expired_capture_teardown_never_joins_an_unfinished_worker() {
        let (release_sender, release_receiver) = mpsc::sync_channel::<()>(0);
        let (finished_sender, finished_receiver) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let _ = release_receiver.recv();
            let _ = finished_sender.send(());
        });

        assert!(!join_capture_worker_after_teardown(Some(worker), true));
        release_sender.send(()).unwrap();
        finished_receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
    }

    #[test]
    fn suspend_ack_waits_for_capture_teardown_and_a_healthy_daemon() {
        let mut lifecycle = SessionLifecycle::default();
        assert!(!sleep_acknowledgement_ready_for_state(
            &lifecycle, true, true
        ));
        assert!(lifecycle.begin_sleep_acknowledgement());
        assert!(!lifecycle.begin_sleep_acknowledgement());
        assert!(!sleep_acknowledgement_ready_for_state(
            &lifecycle, false, true
        ));
        assert!(!sleep_acknowledgement_ready_for_state(
            &lifecycle, true, false
        ));
        assert!(sleep_acknowledgement_ready_for_state(
            &lifecycle, true, true
        ));
    }

    #[test]
    fn ping_readiness_requires_every_runtime_gate() {
        assert!(daemon_ready_for_state(true, true, true, true, true, true));
        for unavailable in 0..6 {
            let mut gates = [true; 6];
            gates[unavailable] = false;
            assert!(!daemon_ready_for_state(
                gates[0], gates[1], gates[2], gates[3], gates[4], gates[5],
            ));
        }
    }

    #[test]
    fn capture_begin_stays_busy_until_prior_save_cleanup_delivers_both_replies() {
        let mut app = idle_app_for_wait_test();
        let session_id = Uuid::new_v4();
        let wait_request_id = Uuid::new_v4();
        let cancel_request_id = Uuid::new_v4();
        let (wait_reply, wait_response) = mpsc::sync_channel(1);
        let (cancel_reply, cancel_response) = mpsc::sync_channel(1);
        let (release_worker, worker_release) = mpsc::sync_channel::<()>(0);
        let (worker_finished, finished_worker) = mpsc::sync_channel(1);
        let completion_published = Arc::new(AtomicBool::new(false));
        let publish_completion = Arc::clone(&completion_published);
        let thread = thread::spawn(move || {
            worker_release.recv().unwrap();
            publish_completion.store(true, Ordering::Release);
            worker_finished.send(()).unwrap();
            Err::<PreparedSave, SaveStageError>(SaveStageError::Cancelled)
        });
        app.save_teardown = Some(SaveTeardown {
            worker: SaveStageWorker {
                cancel: Arc::new(AtomicBool::new(true)),
                completion_published,
                thread,
            },
            deadline: Instant::now() + ROLLBACK_DEADLINE,
        });
        app.deferred_editor_completion = Some(DeferredEditorCompletion {
            session_id,
            waiter: Some(PendingWait {
                request_id: wait_request_id,
                reply: wait_reply,
            }),
            cancel_reply: Some(PendingCancelReply {
                request_id: cancel_request_id,
                reply: cancel_reply,
            }),
            terminal: CaptureTerminalEvent::Cancelled,
        });

        assert!(!app.capture_cleanup_complete());
        let (new_reply, _new_response) = mpsc::sync_channel(1);
        let error = app
            .begin_capture(
                false,
                None,
                NotificationOverrides::default(),
                Uuid::new_v4(),
                new_reply,
            )
            .unwrap_err();
        assert_eq!(error.code, ApiErrorCode::CaptureBusy);
        assert_eq!(app.machine.state(), DaemonState::Idle);
        assert_eq!(wait_response.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(cancel_response.try_recv(), Err(TryRecvError::Empty));

        release_worker.send(()).unwrap();
        finished_worker
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        app.poll_save_teardown();

        assert!(app.capture_cleanup_complete());
        assert_eq!(wait_response.recv().unwrap().request_id, wait_request_id);
        assert_eq!(
            cancel_response.recv().unwrap().request_id,
            cancel_request_id
        );
        let (new_reply, _new_response) = mpsc::sync_channel(1);
        assert_eq!(
            app.begin_capture(
                false,
                None,
                NotificationOverrides::default(),
                Uuid::new_v4(),
                new_reply,
            )
            .unwrap_err()
            .code,
            ApiErrorCode::ProtocolUnavailable
        );
    }
}
