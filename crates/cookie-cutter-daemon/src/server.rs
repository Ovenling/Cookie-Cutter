use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use cookie_cutter_core::EventNotifier;
use cookie_cutter_ipc::{
    ApiError, ApiErrorCode, Request, Response, authenticate_same_uid, read_frame, write_frame,
};
use rustix::event::{PollFd, PollFlags, poll};
use thiserror::Error;

const MAX_PENDING_REQUESTS: usize = 32;
const CLIENT_DEADLINE: Duration = Duration::from_secs(2);
// A configured start can spend up to 30 seconds each on pin hiding, capture,
// and the all-overlay mapping barrier. Keep the IPC worker alive longer than
// that bounded sequence so it cannot report timeout before a later map.
const CAPTURE_START_DEADLINE: Duration = Duration::from_secs(100);
const CONFIG_RELOAD_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct DispatchRequest {
    pub request: Request,
    pub reply: mpsc::SyncSender<Response>,
}

/// Observable outcome of a bounded control-server shutdown.
///
/// `dispatch_responses_written` counts reply-channel response frames accepted
/// by the local socket after shutdown began. It does not prove that a remote
/// client decoded the frame before disconnecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownReport {
    pub fully_drained: bool,
    pub acceptor_stopped: bool,
    pub active_clients: usize,
    pub queued_requests_rejected: usize,
    pub queued_rejection_delivery_failures: usize,
    pub dispatch_responses_written: usize,
    pub dispatch_response_write_failures: usize,
    pub unanswered_dispatches: usize,
    pub owner_dispatch_failures: usize,
    /// Owner responses which failed to reach their local socket during the
    /// server's whole lifetime, including failures before shutdown began.
    pub lifetime_dispatch_response_write_failures: usize,
    /// Owner dispatches which never produced a response during the server's
    /// whole lifetime, including timeouts before shutdown began.
    pub lifetime_unanswered_dispatches: usize,
    /// Owner reply channels which closed without producing any response.
    pub lifetime_owner_dispatch_failures: usize,
    pub acceptor_joined: bool,
}

#[derive(Debug, Default)]
struct LifecycleState {
    stopping: bool,
    acceptor_stopped: bool,
    active_clients: usize,
    queued_requests_rejected: usize,
    queued_rejection_delivery_failures: usize,
    owner_responses_written: usize,
    owner_response_write_failures: usize,
    unanswered_dispatches: usize,
    owner_dispatch_failures: usize,
    shutdown_response_baseline: Option<(usize, usize, usize, usize)>,
}

#[derive(Debug, Default)]
struct Lifecycle {
    state: Mutex<LifecycleState>,
    changed: Condvar,
}

/// Bounded control-connection acceptor. Parsing and slow socket I/O happen on
/// short-lived workers; application state remains owned by the receiver thread.
#[derive(Debug)]
pub struct ControlServer {
    receiver: mpsc::Receiver<DispatchRequest>,
    acceptor: Option<thread::JoinHandle<()>>,
    acceptor_wake: Option<UnixStream>,
    lifecycle: Arc<Lifecycle>,
}

impl ControlServer {
    /// Starts the bounded same-UID control acceptor.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError`] if the listener cannot be made nonblocking or
    /// the acceptor thread cannot be created.
    pub fn start(listener: UnixListener) -> Result<Self, ServerError> {
        Self::start_with_notifier(listener, EventNotifier::default())
    }

    /// Starts the control acceptor and wakes the injected owner notification
    /// after each validated request is queued.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError`] if the listener cannot be made nonblocking or
    /// the acceptor thread cannot be created.
    pub fn start_with_notifier(
        listener: UnixListener,
        owner_wake: EventNotifier,
    ) -> Result<Self, ServerError> {
        listener
            .set_nonblocking(true)
            .map_err(ServerError::Configure)?;
        let (acceptor_wake, worker_wake) = UnixStream::pair().map_err(ServerError::Wake)?;
        acceptor_wake
            .set_nonblocking(true)
            .map_err(ServerError::Wake)?;
        worker_wake
            .set_nonblocking(true)
            .map_err(ServerError::Wake)?;
        let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_REQUESTS);
        let lifecycle = Arc::new(Lifecycle::default());
        let accept_lifecycle = Arc::clone(&lifecycle);
        let acceptor = thread::Builder::new()
            .name("cookie-cutter-ipc-accept".into())
            .spawn(move || {
                let _guard = AcceptorGuard {
                    lifecycle: Arc::clone(&accept_lifecycle),
                    owner_wake: owner_wake.clone(),
                };
                accept_loop(
                    &listener,
                    &worker_wake,
                    &sender,
                    &accept_lifecycle,
                    &owner_wake,
                );
            })
            .map_err(ServerError::Spawn)?;
        Ok(Self {
            receiver,
            acceptor: Some(acceptor),
            acceptor_wake: Some(acceptor_wake),
            lifecycle,
        })
    }

    /// Waits for the next validated request to dispatch on the owner thread.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError::Stopped`] if the acceptor side has ended.
    pub fn recv(&self) -> Result<DispatchRequest, ServerError> {
        self.receiver.recv().map_err(|_| ServerError::Stopped)
    }

    /// Returns the next validated request without blocking the owner loop.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError::Stopped`] once the acceptor and all request
    /// producers have ended and the dispatch queue is empty.
    pub fn try_recv(&self) -> Result<Option<DispatchRequest>, ServerError> {
        match self.receiver.try_recv() {
            Ok(request) => Ok(Some(request)),
            Err(mpsc::TryRecvError::Empty) => {
                let state = lock_state(&self.lifecycle);
                if state.acceptor_stopped && state.active_clients == 0 {
                    Err(ServerError::Stopped)
                } else {
                    Ok(None)
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(ServerError::Stopped),
        }
    }

    /// Waits for a validated request while allowing the owner loop to service
    /// Wayland/editor lifecycle events between bounded waits.
    ///
    /// # Errors
    ///
    /// Returns [`ServerError::Stopped`] when the acceptor side has ended.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<DispatchRequest>, ServerError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(request) => Ok(Some(request)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ServerError::Stopped),
        }
    }

    /// Returns whether the owner dropped a dispatched request without ever
    /// producing a response.
    ///
    /// A client-side write failure or local request timeout is telemetry, not
    /// evidence that application state is unsafe.
    #[must_use]
    pub fn has_ambiguous_dispatch(&self) -> bool {
        let state = lock_state(&self.lifecycle);
        state.owner_dispatch_failures != 0
    }

    /// Atomically closes the owner-dispatch gate and asks the acceptor to stop.
    ///
    /// Call this before application shutdown so no newly parsed request can be
    /// queued while terminal responses are being produced. Existing dispatched
    /// requests retain their reply channels.
    pub fn begin_shutdown(&self) {
        {
            let mut state = lock_state(&self.lifecycle);
            let baseline = (
                state.owner_responses_written,
                state.owner_response_write_failures,
                state.unanswered_dispatches,
                state.owner_dispatch_failures,
            );
            state.shutdown_response_baseline.get_or_insert(baseline);
            state.stopping = true;
            self.lifecycle.changed.notify_all();
        }
        if let Some(wake) = self.acceptor_wake.as_ref() {
            let mut wake = wake;
            let _ = wake.write(&[1]);
        }
    }

    /// Rejects undispatched queued requests and waits up to `timeout` for
    /// accepted client workers to finish their socket write attempts.
    ///
    /// The caller should first invoke [`Self::begin_shutdown`], deliver terminal
    /// application responses, and then call this method. The method is bounded:
    /// workers still blocked after the deadline remain detached and are
    /// reflected by `fully_drained = false` and `active_clients > 0`.
    /// `fully_drained` also requires the acceptor thread to join without a
    /// panic; `acceptor_stopped` alone is only its drop-guard notification.
    pub fn shutdown(&mut self, timeout: Duration) -> ShutdownReport {
        self.begin_shutdown();
        self.reject_queued_requests();

        let started = Instant::now();
        {
            let mut state = lock_state(&self.lifecycle);
            while !(state.acceptor_stopped && state.active_clients == 0) {
                let remaining = timeout.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    break;
                }
                let result = self.lifecycle.changed.wait_timeout(state, remaining);
                let (next, _) = result.unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next;
            }
        }

        // `AcceptorGuard` marks the acceptor stopped from the worker's final
        // stack frame. Once that flag is visible, joining cannot wait on new
        // socket work and lets us distinguish a normal exit from a panic.
        let acceptor_stopped = lock_state(&self.lifecycle).acceptor_stopped;
        let acceptor_joined = if self.acceptor.is_none() {
            true
        } else if acceptor_stopped {
            self.acceptor
                .take()
                .is_some_and(|acceptor| acceptor.join().is_ok())
        } else {
            false
        };

        let state = lock_state(&self.lifecycle);
        let fully_drained = state.acceptor_stopped && state.active_clients == 0 && acceptor_joined;
        let (written_baseline, failed_baseline, unanswered_baseline, owner_failed_baseline) =
            state.shutdown_response_baseline.unwrap_or_default();
        ShutdownReport {
            fully_drained,
            acceptor_stopped: state.acceptor_stopped,
            active_clients: state.active_clients,
            queued_requests_rejected: state.queued_requests_rejected,
            queued_rejection_delivery_failures: state.queued_rejection_delivery_failures,
            dispatch_responses_written: state
                .owner_responses_written
                .saturating_sub(written_baseline),
            dispatch_response_write_failures: state
                .owner_response_write_failures
                .saturating_sub(failed_baseline),
            unanswered_dispatches: state
                .unanswered_dispatches
                .saturating_sub(unanswered_baseline),
            owner_dispatch_failures: state
                .owner_dispatch_failures
                .saturating_sub(owner_failed_baseline),
            lifetime_dispatch_response_write_failures: state.owner_response_write_failures,
            lifetime_unanswered_dispatches: state.unanswered_dispatches,
            lifetime_owner_dispatch_failures: state.owner_dispatch_failures,
            acceptor_joined,
        }
    }

    fn reject_queued_requests(&self) {
        while let Ok(dispatch) = self.receiver.try_recv() {
            let request_id = dispatch.request.request_id;
            let response = Response::failure(
                request_id,
                ApiError::new(ApiErrorCode::ServerBusy, "the daemon is shutting down"),
            );
            let delivered = dispatch.reply.send(response).is_ok();
            let mut state = lock_state(&self.lifecycle);
            if delivered {
                state.queued_requests_rejected += 1;
            } else {
                state.queued_rejection_delivery_failures += 1;
            }
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("could not configure the control listener: {0}")]
    Configure(io::Error),
    #[error("could not create the control-acceptor wake channel: {0}")]
    Wake(io::Error),
    #[error("could not start the control acceptor: {0}")]
    Spawn(io::Error),
    #[error("the control acceptor stopped")]
    Stopped,
}

fn accept_loop(
    listener: &UnixListener,
    wake: &UnixStream,
    sender: &mpsc::SyncSender<DispatchRequest>,
    lifecycle: &Arc<Lifecycle>,
    owner_wake: &EventNotifier,
) {
    loop {
        if lock_state(lifecycle).stopping {
            break;
        }
        if !wait_for_connection(listener, wake, lifecycle) {
            break;
        }
        let stream = match listener.accept() {
            Ok((stream, _address)) => stream,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => {
                eprintln!("cookie-cutterd: control accept failed: {error}");
                break;
            }
        };

        let (reserved, stopping) = {
            let mut state = lock_state(lifecycle);
            if state.stopping {
                (false, true)
            } else if state.active_clients < MAX_PENDING_REQUESTS {
                state.active_clients += 1;
                (true, false)
            } else {
                (false, false)
            }
        };
        if stopping {
            drop(stream);
            break;
        }
        if !reserved {
            reject_overloaded(stream);
            continue;
        }

        let worker_lifecycle = Arc::clone(lifecycle);
        let sender = mpsc::SyncSender::clone(sender);
        let owner_wake = owner_wake.clone();
        if let Err(error) = thread::Builder::new()
            .name("cookie-cutter-ipc-client".into())
            .spawn(move || {
                let _guard = ActiveGuard {
                    lifecycle: Arc::clone(&worker_lifecycle),
                    owner_wake: owner_wake.clone(),
                };
                serve_connection(stream, &sender, &worker_lifecycle, &owner_wake);
            })
        {
            release_active(lifecycle);
            eprintln!("cookie-cutterd: could not start control worker: {error}");
        }
    }
}

fn wait_for_connection(listener: &UnixListener, wake: &UnixStream, lifecycle: &Lifecycle) -> bool {
    loop {
        let mut descriptors = [
            PollFd::new(listener, PollFlags::IN | PollFlags::ERR | PollFlags::HUP),
            PollFd::new(wake, PollFlags::IN | PollFlags::ERR | PollFlags::HUP),
        ];
        match poll(&mut descriptors, None) {
            Ok(_) => {}
            Err(error) if error == rustix::io::Errno::INTR => continue,
            Err(error) => {
                eprintln!("cookie-cutterd: control accept poll failed: {error}");
                return false;
            }
        }
        let listener_ready = descriptors[0].revents();
        let wake_ready = descriptors[1].revents();
        if wake_ready.contains(PollFlags::IN) {
            let mut wake = wake;
            let mut bytes = [0_u8; 64];
            loop {
                match wake.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        if lock_state(lifecycle).stopping {
            return false;
        }
        if wake_ready.intersects(PollFlags::ERR | PollFlags::HUP) {
            eprintln!("cookie-cutterd: control accept wake channel closed");
            return false;
        }
        if listener_ready.intersects(PollFlags::ERR | PollFlags::HUP) {
            eprintln!("cookie-cutterd: control listener closed");
            return false;
        }
        if listener_ready.contains(PollFlags::IN) {
            return true;
        }
    }
}

fn serve_connection(
    mut stream: UnixStream,
    sender: &mpsc::SyncSender<DispatchRequest>,
    lifecycle: &Arc<Lifecycle>,
    owner_wake: &EventNotifier,
) {
    if let Err(error) = configure_stream(&stream) {
        eprintln!("cookie-cutterd: could not configure control deadline: {error}");
        return;
    }
    if authenticate_same_uid(&stream).is_err() {
        return;
    }
    let request: Request = match read_frame(&mut stream) {
        Ok(request) => request,
        Err(_) => return,
    };
    if let Err(error) = request.validate() {
        let response = Response::failure(
            request.request_id,
            ApiError::new(ApiErrorCode::InvalidRequest, error.to_string()),
        );
        let _ = write_frame(&mut stream, &response);
        return;
    }

    let request_id = request.request_id;
    let deadline = dispatch_deadline(&request);
    let (reply, response) = mpsc::sync_channel(1);
    let dispatch = DispatchRequest { request, reply };
    let send_result = {
        let state = lock_state(lifecycle);
        if state.stopping {
            None
        } else {
            Some(sender.try_send(dispatch))
        }
    };
    let Some(send_result) = send_result else {
        let response = Response::failure(
            request_id,
            ApiError::new(ApiErrorCode::ServerBusy, "the daemon is shutting down"),
        );
        let _ = write_frame(&mut stream, &response);
        return;
    };
    match send_result {
        Ok(()) => owner_wake.notify(),
        Err(mpsc::TrySendError::Full(_)) => {
            let response = Response::failure(
                request_id,
                ApiError::new(ApiErrorCode::ServerBusy, "the control queue is full"),
            );
            let _ = write_frame(&mut stream, &response);
            return;
        }
        Err(mpsc::TrySendError::Disconnected(_)) => return,
    }
    let response = if let Some(timeout) = deadline {
        match response.recv_timeout(timeout) {
            Ok(response) => response,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock_state(lifecycle).unanswered_dispatches += 1;
                let response = Response::failure(
                    request_id,
                    ApiError::new(ApiErrorCode::RequestTimeout, "control dispatch timed out"),
                );
                let _ = write_frame(&mut stream, &response);
                return;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let mut state = lock_state(lifecycle);
                state.unanswered_dispatches += 1;
                state.owner_dispatch_failures += 1;
                return;
            }
        }
    } else {
        let Ok(response) = response.recv() else {
            let mut state = lock_state(lifecycle);
            state.unanswered_dispatches += 1;
            state.owner_dispatch_failures += 1;
            return;
        };
        response
    };
    let result = write_frame(&mut stream, &response);
    let mut state = lock_state(lifecycle);
    if result.is_ok() {
        state.owner_responses_written += 1;
    } else {
        state.owner_response_write_failures += 1;
    }
}

fn dispatch_deadline(request: &Request) -> Option<Duration> {
    match &request.body {
        cookie_cutter_ipc::RequestBody::CaptureBegin(params) if params.wait => None,
        cookie_cutter_ipc::RequestBody::CaptureBegin(_)
        | cookie_cutter_ipc::RequestBody::ImageOpen(_)
        | cookie_cutter_ipc::RequestBody::CaptureCancel(_) => Some(CAPTURE_START_DEADLINE),
        cookie_cutter_ipc::RequestBody::ConfigReload(_) => Some(CONFIG_RELOAD_DEADLINE),
        _ => Some(CLIENT_DEADLINE),
    }
}

fn reject_overloaded(mut stream: UnixStream) {
    if configure_stream(&stream).is_err() || authenticate_same_uid(&stream).is_err() {
        return;
    }
    let Ok(request) = read_frame::<_, Request>(&mut stream) else {
        return;
    };
    let response = Response::failure(
        request.request_id,
        ApiError::new(ApiErrorCode::ServerBusy, "too many active control clients"),
    );
    let _ = write_frame(&mut stream, &response);
}

fn configure_stream(stream: &UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(CLIENT_DEADLINE))?;
    stream.set_write_timeout(Some(CLIENT_DEADLINE))
}

#[derive(Debug)]
struct ActiveGuard {
    lifecycle: Arc<Lifecycle>,
    owner_wake: EventNotifier,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        release_active(&self.lifecycle);
        self.owner_wake.notify();
    }
}

#[derive(Debug)]
struct AcceptorGuard {
    lifecycle: Arc<Lifecycle>,
    owner_wake: EventNotifier,
}

impl Drop for AcceptorGuard {
    fn drop(&mut self) {
        let mut state = lock_state(&self.lifecycle);
        state.acceptor_stopped = true;
        self.lifecycle.changed.notify_all();
        drop(state);
        self.owner_wake.notify();
    }
}

fn release_active(lifecycle: &Lifecycle) {
    let mut state = lock_state(lifecycle);
    state.active_clients = state.active_clients.saturating_sub(1);
    lifecycle.changed.notify_all();
}

fn lock_state(lifecycle: &Lifecycle) -> MutexGuard<'_, LifecycleState> {
    lifecycle
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use cookie_cutter_ipc::{
        CaptureBeginParams, DaemonPingParams, DaemonPingResult, ProtocolRange, RequestBody,
        ResponseResult,
    };

    use super::*;

    #[test]
    fn worker_delivers_a_validated_request_to_single_owner_dispatch() {
        let (client, server) = UnixStream::pair().unwrap();
        let (sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        let worker_lifecycle = Arc::clone(&lifecycle);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let worker_wake_count = Arc::clone(&wake_count);
        let worker = thread::spawn(move || {
            serve_connection(
                server,
                &sender,
                &worker_lifecycle,
                &EventNotifier::new(move || {
                    worker_wake_count.fetch_add(1, Ordering::Relaxed);
                }),
            );
        });
        let request = Request::new(RequestBody::DaemonPing(DaemonPingParams {}));
        let request_id = request.request_id;
        let client = thread::spawn(move || {
            let mut client = client;
            write_frame(&mut client, &request).unwrap();
            read_frame::<_, Response>(&mut client).unwrap()
        });

        let dispatch = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        dispatch
            .reply
            .send(Response::success(
                dispatch.request.request_id,
                ResponseResult::Ping(DaemonPingResult {
                    ready: true,
                    daemon_version: "test".into(),
                    protocol: ProtocolRange::default(),
                }),
            ))
            .unwrap();
        let response = client.join().unwrap();
        worker.join().unwrap();
        assert_eq!(response.request_id, request_id);
        assert!(response.ok);
        assert_eq!(wake_count.load(Ordering::Relaxed), 1);
        assert_eq!(lock_state(&lifecycle).owner_responses_written, 1);
    }

    #[test]
    fn owner_timeout_is_not_a_server_failure() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        let server = ControlServer {
            receiver,
            acceptor: Some(thread::spawn(|| {})),
            acceptor_wake: None,
            lifecycle,
        };
        assert!(
            server
                .recv_timeout(Duration::from_millis(1))
                .unwrap()
                .is_none()
        );
        drop(sender);
    }

    #[test]
    fn nonblocking_owner_observes_a_stopped_acceptor_before_sender_drop() {
        let (_sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        lock_state(&lifecycle).acceptor_stopped = true;
        let server = ControlServer {
            receiver,
            acceptor: None,
            acceptor_wake: None,
            lifecycle,
        };

        assert!(matches!(server.try_recv(), Err(ServerError::Stopped)));
    }

    #[test]
    fn client_delivery_failures_and_timeouts_are_telemetry_not_owner_failure() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        {
            let mut state = lock_state(&lifecycle);
            state.acceptor_stopped = true;
            state.owner_response_write_failures = 1;
            state.unanswered_dispatches = 2;
        }
        let mut server = ControlServer {
            receiver,
            acceptor: None,
            acceptor_wake: None,
            lifecycle,
        };

        assert!(!server.has_ambiguous_dispatch());
        server.begin_shutdown();
        let report = server.shutdown(Duration::ZERO);
        assert_eq!(report.dispatch_response_write_failures, 0);
        assert_eq!(report.unanswered_dispatches, 0);
        assert_eq!(report.lifetime_dispatch_response_write_failures, 1);
        assert_eq!(report.lifetime_unanswered_dispatches, 2);
        assert_eq!(report.lifetime_owner_dispatch_failures, 0);
        drop(sender);
    }

    #[test]
    fn dropped_owner_reply_is_fatal_across_the_shutdown_baseline() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        {
            let mut state = lock_state(&lifecycle);
            state.acceptor_stopped = true;
            state.owner_dispatch_failures = 1;
        }
        let mut server = ControlServer {
            receiver,
            acceptor: None,
            acceptor_wake: None,
            lifecycle,
        };

        assert!(server.has_ambiguous_dispatch());
        server.begin_shutdown();
        let report = server.shutdown(Duration::ZERO);
        assert_eq!(report.owner_dispatch_failures, 0);
        assert_eq!(report.lifetime_owner_dispatch_failures, 1);
        drop(sender);
    }

    #[test]
    fn shutdown_waits_for_owner_response_write_acknowledgement() {
        let socket_path = std::env::temp_dir().join(format!(
            "cookie-cutter-control-shutdown-{}.sock",
            uuid::Uuid::new_v4()
        ));
        let listener = UnixListener::bind(&socket_path).unwrap();
        let mut server = ControlServer::start(listener).unwrap();
        let client = thread::spawn({
            let socket_path = socket_path.clone();
            move || {
                let mut stream = UnixStream::connect(socket_path).unwrap();
                let request = Request::new(RequestBody::DaemonPing(DaemonPingParams {}));
                write_frame(&mut stream, &request).unwrap();
                read_frame::<_, Response>(&mut stream).unwrap()
            }
        });

        let dispatch = server
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let request_id = dispatch.request.request_id;
        server.begin_shutdown();
        dispatch
            .reply
            .send(Response::success(
                request_id,
                ResponseResult::Ping(DaemonPingResult {
                    ready: false,
                    daemon_version: "stopping".into(),
                    protocol: ProtocolRange::default(),
                }),
            ))
            .unwrap();

        let report = server.shutdown(Duration::from_secs(1));
        let response = client.join().unwrap();
        assert!(report.fully_drained, "{report:?}");
        assert!(report.acceptor_stopped);
        assert_eq!(report.active_clients, 0);
        assert_eq!(report.dispatch_responses_written, 1);
        assert_eq!(report.dispatch_response_write_failures, 0);
        assert_eq!(report.unanswered_dispatches, 0);
        assert_eq!(response.request_id, request_id);
        assert!(response.ok);
        std::fs::remove_file(socket_path).unwrap();
    }

    #[test]
    fn shutdown_rejects_requests_the_owner_never_dispatched() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (reply, response) = mpsc::sync_channel(1);
        let request = Request::new(RequestBody::DaemonPing(DaemonPingParams {}));
        let request_id = request.request_id;
        sender.send(DispatchRequest { request, reply }).unwrap();
        let lifecycle = Arc::new(Lifecycle::default());
        lock_state(&lifecycle).acceptor_stopped = true;
        let mut server = ControlServer {
            receiver,
            acceptor: None,
            acceptor_wake: None,
            lifecycle,
        };

        let report = server.shutdown(Duration::ZERO);
        let rejected = response.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(report.fully_drained);
        assert_eq!(report.queued_requests_rejected, 1);
        assert_eq!(report.queued_rejection_delivery_failures, 0);
        assert_eq!(rejected.request_id, request_id);
        assert_eq!(rejected.error.unwrap().code, ApiErrorCode::ServerBusy);
    }

    #[test]
    fn shutdown_deadline_reports_workers_that_have_not_drained() {
        let (_sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        lock_state(&lifecycle).active_clients = 1;
        let mut server = ControlServer {
            receiver,
            acceptor: None,
            acceptor_wake: None,
            lifecycle,
        };

        let started = Instant::now();
        let report = server.shutdown(Duration::from_millis(5));
        assert!(!report.fully_drained);
        assert!(!report.acceptor_stopped);
        assert_eq!(report.active_clients, 1);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn shutdown_never_reports_a_panicked_acceptor_as_fully_drained() {
        let (_sender, receiver) = mpsc::sync_channel(1);
        let lifecycle = Arc::new(Lifecycle::default());
        lock_state(&lifecycle).acceptor_stopped = true;
        let acceptor = thread::spawn(|| panic!("synthetic acceptor failure"));
        let mut server = ControlServer {
            receiver,
            acceptor: Some(acceptor),
            acceptor_wake: None,
            lifecycle,
        };

        let report = server.shutdown(Duration::ZERO);
        assert!(!report.fully_drained);
        assert!(report.acceptor_stopped);
        assert!(!report.acceptor_joined);
    }

    #[test]
    fn wait_capture_has_no_deadline_but_start_and_cancel_allow_full_capture_cleanup() {
        let waiting = Request::new(RequestBody::CaptureBegin(CaptureBeginParams {
            wait: true,
            ..CaptureBeginParams::default()
        }));
        let starting = Request::new(RequestBody::CaptureBegin(CaptureBeginParams {
            wait: false,
            ..CaptureBeginParams::default()
        }));
        let cancelling = Request::new(RequestBody::CaptureCancel(
            cookie_cutter_ipc::CaptureCancelParams { session_id: None },
        ));
        let status = Request::new(RequestBody::DaemonPing(DaemonPingParams {}));
        let reload = Request::new(RequestBody::ConfigReload(
            cookie_cutter_ipc::ConfigReloadParams {},
        ));
        assert_eq!(dispatch_deadline(&waiting), None);
        assert_eq!(dispatch_deadline(&starting), Some(CAPTURE_START_DEADLINE));
        assert_eq!(dispatch_deadline(&cancelling), Some(CAPTURE_START_DEADLINE));
        assert_eq!(dispatch_deadline(&status), Some(CLIENT_DEADLINE));
        assert_eq!(dispatch_deadline(&reload), Some(CONFIG_RELOAD_DEADLINE));
    }
}
