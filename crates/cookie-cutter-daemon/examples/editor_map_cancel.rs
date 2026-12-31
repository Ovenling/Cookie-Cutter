//! Opt-in production editor lifecycle probe.
//!
//! This captures every output with the explicitly selected ext image-copy backend, waits until
//! every production editor surface crosses its first-frame callback barrier, immediately cancels,
//! and verifies bounded teardown. It never requests Copy, Save, or Pin and must not run in
//! automated tests.

use std::{
    error::Error,
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use cookie_cutter_core::config::Config;
use cookie_cutter_daemon::{
    EditorCancelReason, EditorCommandError, EditorEvent, EditorHandle, EditorOutcome,
    capture_options, prepare_capture, spawn_editor,
};
use cookie_cutter_wayland::{BackendHealth, BackendPreference, WaylandDiscovery};

const EVENT_POLL: Duration = Duration::from_millis(20);
const FINISH_TIMEOUT: Duration = Duration::from_secs(1);
const OVERALL_TIMEOUT: Duration = Duration::from_secs(20);

fn main() -> Result<(), Box<dyn Error>> {
    let (result_sender, result_receiver) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("cookie-cutter-editor-probe".to_owned())
        .spawn(move || {
            let result = run_probe().map_err(|error| error.to_string());
            let _ = result_sender.send(result);
        })?;
    let result = result_receiver
        .recv_timeout(OVERALL_TIMEOUT)
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "production editor probe exceeded its {} ms overall timeout",
                    OVERALL_TIMEOUT.as_millis()
                ),
            ),
            mpsc::RecvTimeoutError::Disconnected => {
                io::Error::other("production editor probe worker stopped unexpectedly")
            }
        })?;
    worker
        .join()
        .map_err(|_| io::Error::other("production editor probe worker panicked"))?;
    let output_count = result.map_err(io::Error::other)?;
    println!("production editor mapped and cancelled cleanly on {output_count} outputs");
    Ok(())
}

fn run_probe() -> Result<usize, Box<dyn Error>> {
    let mut config = Config::default();
    // A live proof should tolerate a temporarily busy compositor without
    // weakening the production default used by normal captures.
    config.capture.capture_timeout_ms = 5_000;
    config.validate()?;

    let mut discovery = WaylandDiscovery::connect_to_env()?;
    let snapshot = discovery.snapshot();
    let selection = snapshot
        .capabilities
        .select_capture_backend(BackendPreference::ExtImageCopy, &BackendHealth::default())?;
    let transaction = discovery.capture_all_outputs(selection.backend, capture_options(&config))?;
    let capture = prepare_capture(&transaction)?;
    let output_count = capture.outputs.len();
    drop(transaction);
    drop(discovery);

    let mapping_timeout = Duration::from_millis(u64::from(config.capture.capture_timeout_ms))
        .max(Duration::from_secs(5))
        .saturating_add(Duration::from_secs(1));
    let mut editor = spawn_editor(capture, config)?;
    wait_for_mapped(&mut editor, output_count, mapping_timeout)?;
    cancel_and_finish(&mut editor, FINISH_TIMEOUT)?;
    Ok(output_count)
}

fn wait_for_mapped(
    editor: &mut EditorHandle,
    expected_outputs: usize,
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| io::Error::other("mapping deadline overflowed"))?;
    loop {
        if let Some(result) = editor.try_finish() {
            return Err(io::Error::other(format!(
                "editor exited before its mapped barrier: {result:?}"
            ))
            .into());
        }
        let now = Instant::now();
        if now >= deadline {
            cancel_and_finish(editor, FINISH_TIMEOUT)?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("editor did not map within {} ms", timeout.as_millis()),
            )
            .into());
        }
        let wait = EVENT_POLL.min(deadline.saturating_duration_since(now));
        match editor.recv_event_timeout(wait) {
            Ok(Some(EditorEvent::Mapped { output_count, .. })) => {
                if output_count != expected_outputs {
                    cancel_and_finish(editor, FINISH_TIMEOUT)?;
                    return Err(io::Error::other(format!(
                        "mapped barrier reported {output_count} outputs; expected {expected_outputs}"
                    ))
                    .into());
                }
                return Ok(());
            }
            Ok(Some(
                EditorEvent::NoRegionInstructionShown
                | EditorEvent::FinalizeRequested { .. }
                | EditorEvent::FinalizationFailed { .. },
            )) => {
                cancel_and_finish(editor, FINISH_TIMEOUT)?;
                return Err(io::Error::other(
                    "editor emitted an unexpected interactive event before cancellation",
                )
                .into());
            }
            Ok(None) => {}
            Err(EditorCommandError::Disconnected) => {
                thread::sleep(EVENT_POLL);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn cancel_and_finish(editor: &mut EditorHandle, timeout: Duration) -> Result<(), Box<dyn Error>> {
    request_cancel(editor)?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| io::Error::other("finish deadline overflowed"))?;
    loop {
        if let Some(result) = editor.try_finish() {
            return match result? {
                EditorOutcome::Cancelled {
                    reason: EditorCancelReason::Command,
                } => Ok(()),
                other => Err(io::Error::other(format!(
                    "editor returned an unexpected outcome: {other:?}"
                ))
                .into()),
            };
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("editor did not finish within {} ms", timeout.as_millis()),
            )
            .into());
        }
        thread::sleep(EVENT_POLL);
    }
}

fn request_cancel(editor: &EditorHandle) -> Result<(), EditorCommandError> {
    match editor.cancel() {
        Ok(()) | Err(EditorCommandError::Disconnected) => Ok(()),
        Err(error) => Err(error),
    }
}
