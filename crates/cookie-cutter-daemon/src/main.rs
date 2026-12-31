mod app;
mod desktop_notifications;
mod hotkeys;
mod owner_wake;
mod signals;

use std::time::Instant;
use std::{io, process::ExitCode, time::Duration};

use app::DaemonApp;
use cookie_cutter_daemon::{
    ConfigLoader, ControlServer, DaemonEndpoint, LifecycleEvent, LifecycleMonitor,
    LifecycleMonitorConfig, service,
};
use cookie_cutter_ipc::{ApiError, ApiErrorCode, Response, RuntimePaths};
use cookie_cutter_wayland::{CapabilityReport, WaylandDiscovery};
use owner_wake::OwnerWake;
use rustix::{
    event::{PollFd, PollFlags, poll},
    time::Timespec,
};
use signals::{DaemonIntent, SignalMonitor};
use wayland_client::backend::WaylandError;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cookie-cutterd: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let owner_wake = OwnerWake::new()?;
    // Install safe signal forwarding before any of the Wayland worker threads
    // are created. All resulting work still runs on this owner thread.
    let mut signals = SignalMonitor::new(owner_wake.notifier())?;
    let config_loader = ConfigLoader::discover();
    let active_config = config_loader.load_runtime()?;
    let paths = RuntimePaths::discover()?;
    let endpoint = DaemonEndpoint::bind(&paths)?;

    let mut discovery = if ovenling_hotkeys::x11_session() {
        // Check the real server before advertising capture readiness. Each
        // capture worker obtains a fresh connection and monitor snapshot.
        ovenling_x11::Desktop::connect()?.monitors()?;
        None
    } else {
        Some(WaylandDiscovery::connect_to_env()?)
    };
    let report = discovery.as_mut().map(|connection| {
        let capabilities = connection.snapshot().capabilities;
        // Discovery events are edge notifications, not daemon history. The
        // long-lived owner consumes them here so topology churn cannot retain
        // an ever-growing cloned event log.
        let _ = connection.take_events();
        capabilities
    });
    let mut app = DaemonApp::new(config_loader, active_config, report, owner_wake.notifier())?;
    // Do not advertise capture readiness until logind subscriptions are live
    // and the delay inhibitor is actually held.
    let monitor = LifecycleMonitor::spawn_with_notifier(
        LifecycleMonitorConfig {
            application: "Cookie Cutter",
            ..LifecycleMonitorConfig::default()
        },
        owner_wake.notifier(),
    )?;
    app.handle_lifecycle_event(if monitor.initial_locked() {
        LifecycleEvent::Locked
    } else {
        LifecycleEvent::Unlocked
    });
    let mut lifecycle = Some(monitor);
    app.enable_parallel_editor_startup();
    let mut server =
        ControlServer::start_with_notifier(endpoint.try_clone_listener()?, owner_wake.notifier())?;
    let readiness = if app.capture_registry_ready() {
        "Control socket ready; interactive capture protocols available"
    } else {
        "Control socket ready; interactive capture capability unavailable"
    };
    if let Err(error) = service::ready(readiness) {
        eprintln!("cookie-cutterd: service readiness notification failed: {error}");
    }

    let result = owner_loop(
        &server,
        &mut signals,
        &mut lifecycle,
        &mut discovery,
        &mut app,
        &owner_wake,
    );
    // Close the dispatch gate before cancellation emits terminal responses,
    // then retain the socket workers until their bounded write attempts end.
    server.begin_shutdown();
    if let Err(error) = service::stopping() {
        eprintln!("cookie-cutterd: service stopping notification failed: {error}");
    }
    // Surface teardown must complete while a racing PrepareForSleep still has
    // its inhibitor held. Stop the lifecycle worker only afterwards.
    let fatal_shutdown = result.as_ref().err().map(|_| {
        ApiError::new(
            ApiErrorCode::InternalInvariant,
            "the daemon is stopping after a fatal runtime failure",
        )
    });
    let app_shutdown_ok = match app.shutdown(fatal_shutdown) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("cookie-cutterd: application teardown failed: {error}");
            false
        }
    };
    if let Some(monitor) = lifecycle.as_ref() {
        monitor.request_shutdown();
    }
    let lifecycle_shutdown_ok = lifecycle
        .take()
        .is_none_or(|monitor| match monitor.shutdown() {
            Ok(()) => true,
            Err(error) => {
                eprintln!("cookie-cutterd: logind lifecycle monitor did not stop cleanly: {error}");
                false
            }
        });
    let shutdown = server.shutdown(Duration::from_secs(3));
    let drain_ok = shutdown.fully_drained
        && shutdown.acceptor_joined
        && shutdown.owner_dispatch_failures == 0
        && shutdown.lifetime_owner_dispatch_failures == 0;
    if !drain_ok {
        eprintln!(
            "cookie-cutterd: control shutdown was incomplete (acceptor_joined={}, active={}, write_failures={}, lifetime_write_failures={}, rejection_failures={}, unanswered={}, lifetime_unanswered={}, owner_failures={}, lifetime_owner_failures={})",
            shutdown.acceptor_joined,
            shutdown.active_clients,
            shutdown.dispatch_response_write_failures,
            shutdown.lifetime_dispatch_response_write_failures,
            shutdown.queued_rejection_delivery_failures,
            shutdown.unanswered_dispatches,
            shutdown.lifetime_unanswered_dispatches,
            shutdown.owner_dispatch_failures,
            shutdown.lifetime_owner_dispatch_failures
        );
    }
    result?;
    if !app_shutdown_ok {
        return Err(io::Error::other("application teardown did not complete cleanly").into());
    }
    if !lifecycle_shutdown_ok {
        return Err(io::Error::other("logind lifecycle monitor did not stop cleanly").into());
    }
    drain_ok
        .then_some(())
        .ok_or_else(|| io::Error::other("control responses did not fully drain").into())
}

fn owner_loop(
    server: &ControlServer,
    signals: &mut SignalMonitor,
    lifecycle: &mut Option<LifecycleMonitor>,
    discovery: &mut Option<WaylandDiscovery>,
    app: &mut DaemonApp,
    owner_wake: &OwnerWake,
) -> Result<(), Box<dyn std::error::Error>> {
    use ovenling_tray::{Action, Tray, launch};
    let (tx, rx) = std::sync::mpsc::channel();
    let notifier = owner_wake.notifier();
    let _tray = Tray::start(
        "Cookie Cutter",
        "ing.ovenl.cookie_cutter",
        "Capture screenshot",
        include_bytes!("../../cookie-cutter-editor/assets/settings/cookie-cutter.png"),
        move |action| {
            let _ = tx.send(action);
            notifier.notify();
        },
    );
    loop {
        while let Ok(action) = rx.try_recv() {
            match action {
                Action::Primary => launch("cookie-cutter", &["capture"], action),
                Action::Settings | Action::About => launch("cookie-cutter-settings", &[], action),
                Action::Quit => return Ok(()),
            }
        }
        exit_on_ambiguous_dispatch(server)?;
        match signals.poll_intent()? {
            Some(DaemonIntent::Reload) => {
                if let Err(error) = app.reload_from_signal() {
                    eprintln!("cookie-cutterd: SIGHUP configuration reload failed: {error}");
                }
            }
            Some(DaemonIntent::Shutdown) => return Ok(()),
            None => {}
        }
        maintain_lifecycle(lifecycle, app);
        acknowledge_sleep_if_ready(lifecycle.as_ref(), app);
        maintain_wayland(discovery, app);
        exit_on_fatal_wayland(app)?;
        // Always consume an already queued dispatch before sleeping. Multiple
        // producers may coalesce into one wake byte, while fairness still
        // deliberately limits this loop to one owner dispatch per turn.
        let dispatch = receive_or_wait(
            server,
            owner_wake,
            discovery.as_ref(),
            app.owner_wait_timeout(),
        )?;
        // Signals and logind events can arrive while the owner is waiting for
        // IPC. Observe them again before dispatch or tick is allowed to
        // publish a staged Save, clipboard claim, or pin.
        match signals.poll_intent()? {
            Some(DaemonIntent::Reload) => {
                if let Err(error) = app.reload_from_signal() {
                    eprintln!("cookie-cutterd: SIGHUP configuration reload failed: {error}");
                }
            }
            Some(DaemonIntent::Shutdown) => {
                reject_received_dispatch_for_shutdown(dispatch);
                return Ok(());
            }
            None => {}
        }
        maintain_lifecycle(lifecycle, app);
        acknowledge_sleep_if_ready(lifecycle.as_ref(), app);
        maintain_wayland(discovery, app);
        exit_on_fatal_wayland(app)?;
        if let Some(dispatch) = dispatch {
            app.dispatch(dispatch, discovery);
            exit_on_fatal_wayland(app)?;
        }
        // Destination publication is advanced only after this request window,
        // so a queued CaptureCancel can win while a save is still staged.
        app.process_hotkeys();
        app.tick();
        acknowledge_sleep_if_ready(lifecycle.as_ref(), app);
        exit_on_fatal_wayland(app)?;
        exit_on_ambiguous_dispatch(server)?;
    }
}

fn receive_or_wait(
    server: &ControlServer,
    owner_wake: &OwnerWake,
    discovery: Option<&WaylandDiscovery>,
    timeout: Option<Duration>,
) -> Result<Option<cookie_cutter_daemon::DispatchRequest>, Box<dyn std::error::Error>> {
    receive_queued_or_wait(
        || server.try_recv().map_err(Into::into),
        || wait_for_owner_event(owner_wake, discovery, timeout).map_err(Into::into),
    )
}

fn receive_queued_or_wait<T, E>(
    mut receive: impl FnMut() -> Result<Option<T>, E>,
    wait: impl FnOnce() -> Result<(), E>,
) -> Result<Option<T>, E> {
    if let Some(item) = receive()? {
        return Ok(Some(item));
    }
    wait()?;
    receive()
}

fn wait_for_owner_event(
    owner_wake: &OwnerWake,
    discovery: Option<&WaylandDiscovery>,
    timeout: Option<Duration>,
) -> io::Result<()> {
    let interests = PollFlags::IN | PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL;
    let deadline = timeout
        .map(|timeout| {
            Instant::now().checked_add(timeout).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "owner wait deadline overflow")
            })
        })
        .transpose()?;
    loop {
        let remaining = deadline.map(|deadline| remaining_until(deadline, Instant::now()));
        let timeout = remaining.map(duration_to_timespec);
        let mut descriptors = Vec::with_capacity(2);
        descriptors.push(PollFd::new(owner_wake, interests));
        if let Some(discovery) = discovery {
            descriptors.push(PollFd::new(discovery, interests));
        }
        match poll(&mut descriptors, timeout.as_ref()) {
            Ok(_) => {}
            Err(error) if error == rustix::io::Errno::INTR => continue,
            Err(error) => return Err(io::Error::from(error)),
        }
        let wake_readiness = descriptors[0].revents();
        drop(descriptors);
        if wake_readiness.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            return Err(io::Error::other(format!(
                "owner wake channel closed with readiness {wake_readiness:?}"
            )));
        }
        if wake_readiness.contains(PollFlags::IN) {
            owner_wake.drain()?;
        }
        return Ok(());
    }
}

fn remaining_until(deadline: Instant, now: Instant) -> Duration {
    deadline.saturating_duration_since(now)
}

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

fn reject_received_dispatch_for_shutdown(dispatch: Option<cookie_cutter_daemon::DispatchRequest>) {
    let Some(dispatch) = dispatch else {
        return;
    };
    let _ = dispatch.reply.send(Response::failure(
        dispatch.request.request_id,
        ApiError::new(ApiErrorCode::ServerBusy, "the daemon is shutting down"),
    ));
}

fn maintain_lifecycle(lifecycle: &mut Option<LifecycleMonitor>, app: &mut DaemonApp) {
    let mut monitor_failed = false;
    loop {
        let event = match lifecycle.as_ref().map(LifecycleMonitor::try_recv) {
            Some(Ok(event)) => event,
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => break,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                eprintln!("cookie-cutterd: logind lifecycle monitor disconnected");
                app.mark_lifecycle_monitor_lost();
                monitor_failed = true;
                break;
            }
            None => return,
        };
        if let LifecycleEvent::MonitorFailed(failure) = event {
            eprintln!("cookie-cutterd: logind lifecycle monitoring stopped: {failure:?}");
            monitor_failed = true;
        }
        app.handle_lifecycle_event(event);
        if monitor_failed {
            break;
        }
    }
    if monitor_failed && let Some(monitor) = lifecycle.take() {
        let _ = monitor.shutdown();
    }
}

fn acknowledge_sleep_if_ready(lifecycle: Option<&LifecycleMonitor>, app: &mut DaemonApp) {
    if !app.sleep_acknowledgement_ready() {
        return;
    }
    let result = lifecycle
        .ok_or("the logind lifecycle monitor is unavailable")
        .and_then(|monitor| {
            monitor
                .acknowledge_sleep_starting()
                .map_err(|_| "the bounded logind acknowledgement was rejected")
        });
    if result.is_ok() {
        app.complete_sleep_acknowledgement();
    } else {
        eprintln!("cookie-cutterd: suspend teardown acknowledgement failed");
        app.fail_sleep_acknowledgement();
    }
}

fn maintain_wayland(discovery: &mut Option<WaylandDiscovery>, app: &mut DaemonApp) {
    let Some(connection) = discovery.as_mut() else {
        return;
    };
    let result = maintain_wayland_connection(connection);
    match result {
        Ok(Some(report)) => app.install_report(report),
        Ok(None) => {}
        Err(reason) => {
            app.mark_wayland_disconnected(reason);
            *discovery = None;
        }
    }
}

fn maintain_wayland_connection(
    connection: &mut WaylandDiscovery,
) -> Result<Option<CapabilityReport>, String> {
    let mut changed = connection
        .dispatch_pending()
        .map_err(|error| format!("Wayland discovery dispatch failed: {error}"))?
        > 0;
    connection
        .flush()
        .map_err(|error| format!("Wayland discovery flush failed: {error}"))?;
    let Some(read_guard) = connection.prepare_read() else {
        changed |= connection
            .dispatch_pending()
            .map_err(|error| format!("Wayland discovery dispatch failed: {error}"))?
            > 0;
        let capabilities = changed.then(|| connection.snapshot().capabilities);
        let _ = connection.take_events();
        return Ok(capabilities);
    };
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let (ready, readiness) = {
        let mut descriptor = [PollFd::new(&*connection, PollFlags::IN)];
        let ready = poll(&mut descriptor, Some(&timeout))
            .map_err(|error| format!("Wayland discovery poll failed: {error}"))?;
        (ready, descriptor[0].revents())
    };
    if readiness.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
        drop(read_guard);
        return Err(format!(
            "Wayland discovery socket closed with readiness {readiness:?}"
        ));
    }
    if ready == 0 || !readiness.contains(PollFlags::IN) {
        drop(read_guard);
        let capabilities = changed.then(|| connection.snapshot().capabilities);
        let _ = connection.take_events();
        return Ok(capabilities);
    }
    match read_guard.read() {
        Ok(_) => {}
        Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(format!("Wayland discovery read failed: {error}")),
    }
    changed |= connection
        .dispatch_pending()
        .map_err(|error| format!("Wayland discovery dispatch failed: {error}"))?
        > 0;
    let capabilities = changed.then(|| connection.snapshot().capabilities);
    let _ = connection.take_events();
    Ok(capabilities)
}

fn exit_on_fatal_wayland(app: &mut DaemonApp) -> io::Result<()> {
    if let Some(error) = app.take_fatal_error() {
        return Err(io::Error::other(error));
    }
    Ok(())
}

fn exit_on_ambiguous_dispatch(server: &ControlServer) -> io::Result<()> {
    if server.has_ambiguous_dispatch() {
        Err(io::Error::other(
            "the owner dropped an accepted control request without producing a response",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::VecDeque,
        sync::mpsc,
        time::{Duration, Instant},
    };

    use cookie_cutter_daemon::DispatchRequest;
    use cookie_cutter_ipc::{ApiErrorCode, DaemonPingParams, Request, RequestBody};

    use super::{receive_queued_or_wait, reject_received_dispatch_for_shutdown, remaining_until};

    #[test]
    fn coalesced_dispatches_are_drained_before_the_owner_waits_again() {
        let queue = RefCell::new(VecDeque::from([17_u8, 23_u8]));
        let first = receive_queued_or_wait(
            || Ok::<_, ()>(queue.borrow_mut().pop_front()),
            || panic!("an already queued dispatch must bypass owner poll"),
        )
        .unwrap();
        let second = receive_queued_or_wait(
            || Ok::<_, ()>(queue.borrow_mut().pop_front()),
            || panic!("a coalesced second dispatch must bypass owner poll"),
        )
        .unwrap();

        assert_eq!(first, Some(17));
        assert_eq!(second, Some(23));
    }

    #[test]
    fn interrupted_waits_reuse_the_original_absolute_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(50);

        assert_eq!(
            remaining_until(deadline, started + Duration::from_millis(20)),
            Duration::from_millis(30)
        );
        assert_eq!(
            remaining_until(deadline, started + Duration::from_millis(60)),
            Duration::ZERO
        );
    }

    #[test]
    fn shutdown_intent_rejects_a_request_received_during_the_owner_wait() {
        let request = Request::new(RequestBody::DaemonPing(DaemonPingParams {}));
        let request_id = request.request_id;
        let (reply, response) = mpsc::sync_channel(1);
        reject_received_dispatch_for_shutdown(Some(DispatchRequest { request, reply }));

        let response = response.recv().unwrap();
        assert_eq!(response.request_id, request_id);
        assert_eq!(response.error.unwrap().code, ApiErrorCode::ServerBusy);
    }
}
