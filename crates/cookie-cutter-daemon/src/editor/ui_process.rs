use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{finalize::FinalizeError, owner_wake::OwnerWake};
use cookie_cutter_core::EventNotifier;
use cookie_cutter_core::{
    EditorDocument, ExportPlan, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation,
    OutputTransform, Point, ToolKind, config::Config, protected_mapping_allocation_bytes,
};
use cookie_cutter_render::{Image, RenderError};

use super::scene_sync::SceneSender;
use crate::PreparedCapture;
use cookie_cutter_editor_protocol::{
    CanvasMetadata, CanvasOutput, CanvasState, EditorBootstrap, EditorCommand, EditorControl,
    ExportRequest,
    frame_transport::{FrameReader, send_frame},
};

#[derive(Debug)]
enum ToolbarReport {
    Command(Box<EditorCommand>),
    Invalid,
    Stopped,
}

#[derive(Debug)]
pub(super) struct PresentationProcess {
    child: Child,
    input: Arc<Mutex<ChildStdin>>,
    pending_export: Arc<Mutex<Option<PendingExport>>>,
    header_limit: Arc<AtomicUsize>,
    reports: Receiver<ToolbarReport>,
    wake: OwnerWake,
    reader: Option<JoinHandle<()>>,
    // Covers shared frame pages for the entire helper lifetime, including egui caches.
    frame_memory: Vec<ImageMemoryReservation>,
    scene_sender: Option<SceneSender>,
    clipboard_memory: Option<ImageMemoryReservation>,
}

/// A egui helper initializing alongside capture, with no pixels or mapped windows.
/// Consumed by one editor session, then destroyed with that session.
#[derive(Debug)]
pub struct EditorPreload {
    process: PresentationProcess,
}

impl EditorPreload {
    /// Starts graphics initialization asynchronously. Dropping this value
    /// terminates and joins the helper; failures can fall back to cold startup.
    ///
    /// # Errors
    /// Returns the helper launch or private-pipe setup error.
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            process: PresentationProcess::prewarm()?,
        })
    }
}

impl PresentationProcess {
    pub(super) fn spawn(
        capture: &PreparedCapture,
        config: &Config,
        active_tool: ToolKind,
        memory_budget: &ImageMemoryBudget,
        preloaded: Option<EditorPreload>,
    ) -> Result<Self, String> {
        let mut process = match preloaded {
            Some(mut preload) => {
                if matches!(preload.process.child.try_wait(), Ok(None)) {
                    preload.process
                } else {
                    Self::prewarm()?
                }
            }
            None => Self::prewarm()?,
        };
        process.scene_sender = Some(SceneSender::default());
        process.header_limit.store(
            config
                .limits
                .maximum_text_bytes
                .saturating_mul(6)
                .saturating_add(65_536),
            Ordering::Release,
        );
        let bootstrap = EditorBootstrap {
            editor: config.editor.clone(),
            pantry: config.pantry.clone(),
            rolling_pin: config.rolling_pin.clone(),
            region_targets: capture.region_targets.clone(),
            output_names: capture
                .presentations
                .iter()
                .map(|output| output.output_name.clone())
                .collect(),
            canvas_outputs: capture
                .presentations
                .iter()
                .map(|output| CanvasOutput {
                    output_name: output.output_name.clone(),
                    logical_rect: output.logical_rect,
                    document_rect: output.document_rect,
                })
                .collect(),
            active_tool,
            tool_defaults: config.tools.clone(),
            profiles: config.profiles.tools(),
            save_as: capture.imported_image.is_some(),
            maximum_frame_bytes: config.limits.maximum_image_memory_bytes(),
        };
        process.send_control(&EditorControl::BeginSession {
            bootstrap: Box::new(bootstrap),
        })?;
        process.send_initial_frames(capture, memory_budget)?;
        Ok(process)
    }

    fn prewarm() -> Result<Self, String> {
        let wake = OwnerWake::new()
            .map_err(|error| format!("could not create egui wake socket: {error}"))?;
        let reader_wake = wake.notifier();
        let executable = std::env::current_exe()
            .map_err(|error| format!("could not resolve daemon executable: {error}"))?
            .with_file_name("cookie-cutter-editor");
        let (input, helper_input) = UnixStream::pair()
            .map_err(|error| format!("could not create egui control socket: {error}"))?;
        input
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| format!("could not bound egui control writes: {error}"))?;
        let (stdout, helper_output) = UnixStream::pair()
            .map_err(|error| format!("could not create egui reply socket: {error}"))?;
        let mut command = Command::new(&executable);
        let mut child = command
            .stdin(Stdio::from(OwnedFd::from(helper_input)))
            .stdout(Stdio::from(OwnedFd::from(helper_output)))
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| {
                format!(
                    "could not launch the egui toolbar helper {}: {error}",
                    executable.display()
                )
            })?;
        // Release the parent's copies of both child endpoints before reading.
        drop(command);
        let input = ChildStdin::from(OwnedFd::from(input));
        let (sender, reports) = mpsc::channel();
        let pending_export = Arc::new(Mutex::new(None));
        let reader_pending = Arc::clone(&pending_export);
        let header_limit = Arc::new(AtomicUsize::new(65_536));
        let reader_header_limit = Arc::clone(&header_limit);
        let reader = match thread::Builder::new()
            .name("cookie-cutter-editor-reader".to_owned())
            .spawn(move || {
                // Queue termination before waking, including on reader panic.
                let _exit = ToolbarReaderExit {
                    sender: sender.clone(),
                    wake: reader_wake.clone(),
                };
                let result = read_reports(
                    BufReader::new(FrameReader::new(stdout)),
                    &sender,
                    &reader_pending,
                    &reader_header_limit,
                    &reader_wake,
                );
                if let Some(pending) = reader_pending.lock().expect("export lock poisoned").take() {
                    let _ = pending
                        .reply
                        .send(Err("egui render stream closed".to_owned()));
                }
                if result.is_err() {
                    let _ = sender.send(ToolbarReport::Invalid);
                    reader_wake.notify();
                }
            }) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not start egui toolbar reader: {error}"));
            }
        };
        Ok(Self {
            child,
            input: Arc::new(Mutex::new(input)),
            pending_export,
            header_limit,
            reports,
            wake,
            reader: Some(reader),
            frame_memory: Vec::new(),
            scene_sender: None,
            clipboard_memory: None,
        })
    }

    fn send_initial_frames(
        &mut self,
        capture: &PreparedCapture,
        budget: &ImageMemoryBudget,
    ) -> Result<(), String> {
        let started = Instant::now();
        let frame_bytes = canvas_sources(capture).try_fold(0_u64, |total, output| {
            protected_mapping_allocation_bytes(output.image.as_rgba().len() as u64)
                .and_then(|bytes| total.checked_add(bytes))
                .ok_or("egui shared frame memory overflow")
        })?;
        self.frame_memory = reserve_frame_handoff(capture, budget)?;
        let mut reused_bytes = 0_u64;
        let mut opaque_bytes = 0_u64;
        let mut input = self.input.lock().map_err(|_| "egui input lock poisoned")?;
        for output in canvas_sources(capture) {
            reused_bytes += send_output_frame(&mut *input, output, budget)?;
            if output.image.known_opaque() {
                opaque_bytes += output.image.as_rgba().len() as u64;
            }
        }
        eprintln!(
            "Cookie Cutter frame handoff: shared_bytes={frame_bytes} reused_bytes={reused_bytes} opaque_bytes={opaque_bytes} prepare_send_ms={:.1}",
            started.elapsed().as_secs_f64() * 1_000.0
        );
        Ok(())
    }

    pub(super) fn claim_png(
        &mut self,
        request_id: u64,
        bytes: &[u8],
        budget: &ImageMemoryBudget,
        cancel: &AtomicBool,
    ) -> Result<(), cookie_cutter_wayland::ClipboardFailure> {
        use cookie_cutter_wayland::ClipboardFailure;
        // Charge both original and helper PNG throughout the IPC overlap.
        let memory = budget
            .try_reserve(bytes.len() as u64)
            .map_err(|_| ClipboardFailure::SourceLimit)?;
        self.clipboard_memory = Some(memory);
        let result = self.claim_png_inner(request_id, bytes, cancel);
        if result.is_err() {
            self.stop();
            self.clipboard_memory = None;
        }
        result
    }

    fn claim_png_inner(
        &mut self,
        request_id: u64,
        bytes: &[u8],
        cancel: &AtomicBool,
    ) -> Result<(), cookie_cutter_wayland::ClipboardFailure> {
        use cookie_cutter_wayland::ClipboardFailure;
        let deadline = Instant::now() + Duration::from_secs(5);
        write_clipboard_png(&self.input, request_id, bytes, cancel, deadline)?;
        loop {
            check_clipboard_deadline(cancel, deadline)?;
            let report = match self.reports.recv_timeout(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(10)),
            ) {
                Ok(report) => report,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ClipboardFailure::Disconnected);
                }
            };
            match report {
                ToolbarReport::Command(command) => match *command {
                    EditorCommand::ClipboardClaimed { request_id: id } if id == request_id => {
                        self.frame_memory.clear();
                        self.scene_sender = None;
                        return Ok(());
                    }
                    EditorCommand::ClipboardFailed { request_id: id } if id == request_id => {
                        return Err(ClipboardFailure::InputSerialRequired);
                    }
                    EditorCommand::Closed
                    | EditorCommand::ClipboardClaimed { .. }
                    | EditorCommand::ClipboardFailed { .. } => {
                        return Err(ClipboardFailure::InvalidCoreClaim);
                    }
                    _ => {}
                },
                ToolbarReport::Invalid | ToolbarReport::Stopped => {
                    return Err(ClipboardFailure::Disconnected);
                }
            }
        }
    }

    pub(super) fn wake_source(&self) -> &OwnerWake {
        &self.wake
    }

    pub(super) fn send_control(&mut self, control: &EditorControl) -> Result<(), String> {
        write_control(&self.input, control)
    }

    pub(super) fn send_canvas_state(
        &mut self,
        state: CanvasState,
        drawing: bool,
    ) -> Result<(), String> {
        match self.scene_sender.as_mut() {
            Some(sender) if drawing => {
                sender.send_stroke(state, |control| write_control(&self.input, control))
            }
            Some(sender) => sender.send(state, |control| write_control(&self.input, control)),
            None => write_control(
                &self.input,
                &EditorControl::CanvasState {
                    state: Box::new(state),
                },
            ),
        }
    }

    pub(super) fn try_send_metadata(
        &mut self,
        objects: &[cookie_cutter_core::SceneObject],
        metadata: impl FnOnce() -> CanvasMetadata,
    ) -> Result<bool, String> {
        match self.scene_sender.as_mut() {
            Some(sender) => sender.try_send_metadata(objects, metadata, |control| {
                write_control(&self.input, control)
            }),
            None => Ok(false),
        }
    }

    pub(super) fn render_client(&self) -> PreviewRenderClient {
        PreviewRenderClient {
            input: Arc::clone(&self.input),
            pending: Arc::clone(&self.pending_export),
        }
    }

    pub(super) fn try_command(&mut self) -> Result<Option<EditorCommand>, String> {
        match self.reports.try_recv() {
            Ok(ToolbarReport::Command(command)) => Ok(Some(*command)),
            Ok(ToolbarReport::Invalid) => Err("egui toolbar emitted an invalid command".to_owned()),
            Ok(ToolbarReport::Stopped) => Err("egui toolbar stopped unexpectedly".to_owned()),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err("egui toolbar command stream disconnected".to_owned())
            }
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl cookie_cutter_wayland::ExternalClipboardOwner for PresentationProcess {
    fn dispatch(
        &mut self,
        wake: &UnixStream,
    ) -> Result<bool, cookie_cutter_wayland::ClipboardFailure> {
        use cookie_cutter_wayland::ClipboardFailure;
        // The private helper's output pipe and lifecycle commands each wake this poll.
        let mut fds = [
            rustix::event::PollFd::new(wake, rustix::event::PollFlags::IN),
            rustix::event::PollFd::new(&self.wake, rustix::event::PollFlags::IN),
        ];
        match rustix::event::poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => return Ok(true),
            Err(_) => return Err(ClipboardFailure::Dispatch),
        }
        self.wake
            .drain()
            .map_err(|_| ClipboardFailure::Disconnected)?;
        loop {
            match self.reports.try_recv() {
                Ok(ToolbarReport::Command(command))
                    if matches!(*command, EditorCommand::Closed) =>
                {
                    return Ok(false);
                }
                Ok(ToolbarReport::Command(_)) => {}
                Ok(ToolbarReport::Invalid | ToolbarReport::Stopped)
                | Err(TryRecvError::Disconnected) => return Ok(false),
                Err(TryRecvError::Empty) => return Ok(true),
            }
        }
    }
}

#[derive(Debug)]
struct RenderReply {
    image: Image,
    // Keep the in-flight allocation covered even if the worker was cancelled.
    _memory: ImageMemoryReservation,
}

#[derive(Debug)]
struct PendingExport {
    request_id: u64,
    width: u32,
    height: u32,
    memory: ImageMemoryReservation,
    cancel: Arc<AtomicBool>,
    reply: mpsc::Sender<Result<RenderReply, String>>,
}

#[derive(Debug, Clone)]
pub(super) struct PreviewRenderClient {
    input: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<Option<PendingExport>>>,
}

impl PreviewRenderClient {
    #[allow(
        clippy::cast_precision_loss,
        reason = "export pixel coordinates are bounded by the validated planner"
    )]
    pub(super) fn render(
        &self,
        request_id: u64,
        plan: &ExportPlan,
        document: &EditorDocument,
        memory: &ImageMemoryReservation,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Image, FinalizeError> {
        let (reply, receiver) = mpsc::channel();
        {
            let mut pending = self.pending.lock().expect("export lock poisoned");
            if pending.is_some() {
                return Err(FinalizeError::Preview(
                    "previous preview render is still finishing".to_owned(),
                ));
            }
            *pending = Some(PendingExport {
                request_id,
                width: plan.width,
                height: plan.height,
                memory: memory.clone(),
                cancel: Arc::clone(cancel),
                reply,
            });
        }
        let control = EditorControl::RenderExport {
            request: Box::new(ExportRequest {
                allow_shared: true,
                request_id,
                width: plan.width,
                height: plan.height,
                origin: Point::new(
                    plan.bounds_eps.min_x as f64 / plan.export_scale(),
                    plan.bounds_eps.min_y as f64 / plan.export_scale(),
                ),
                scale: plan.export_scale(),
                output_names: plan.intersecting_output_ids.clone(),
                objects: document.scene_objects.clone(),
            }),
        };
        if let Err(error) = write_control(&self.input, &control) {
            self.pending.lock().expect("export lock poisoned").take();
            return Err(FinalizeError::Preview(error));
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(RenderError::Cancelled.into());
            }
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(reply)) => return Ok(reply.image),
                Ok(Err(error)) => return Err(FinalizeError::Preview(error)),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FinalizeError::Preview(
                        "preview render disconnected".to_owned(),
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                    return Err(FinalizeError::Preview(
                        "preview render timed out".to_owned(),
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

fn check_clipboard_deadline(
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), cookie_cutter_wayland::ClipboardFailure> {
    use cookie_cutter_wayland::ClipboardFailure;
    if cancel.load(Ordering::Acquire) {
        return Err(ClipboardFailure::TransferCancelled);
    }
    if Instant::now() >= deadline {
        return Err(ClipboardFailure::TransferTimedOut);
    }
    Ok(())
}

fn write_clipboard_png(
    input: &Mutex<ChildStdin>,
    request_id: u64,
    bytes: &[u8],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), cookie_cutter_wayland::ClipboardFailure> {
    use cookie_cutter_wayland::ClipboardFailure;
    let input = loop {
        check_clipboard_deadline(cancel, deadline)?;
        match input.try_lock() {
            Ok(input) => break input,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(ClipboardFailure::TransferSetup);
            }
            Err(std::sync::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(5)),
        }
    };
    let mut header = serde_json::to_vec(&EditorControl::ClipboardPng {
        request_id,
        byte_len: bytes.len(),
    })
    .map_err(|_| ClipboardFailure::TransferSetup)?;
    header.push(b'\n');
    let flags = rustix::fs::fcntl_getfl(&*input).map_err(|_| ClipboardFailure::TransferSetup)?;
    // The helper is retired after this command, or terminated on any failure.
    rustix::fs::fcntl_setfl(&*input, flags | rustix::fs::OFlags::NONBLOCK)
        .map_err(|_| ClipboardFailure::TransferSetup)?;
    for mut remaining in [header.as_slice(), bytes] {
        while !remaining.is_empty() {
            check_clipboard_deadline(cancel, deadline)?;
            match rustix::io::write(&*input, remaining) {
                Ok(0) => return Err(ClipboardFailure::Disconnected),
                Ok(count) => remaining = &remaining[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::AGAIN) => {
                    let timeout = rustix::event::Timespec::try_from(
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(10)),
                    )
                    .map_err(|_| ClipboardFailure::TransferSetup)?;
                    let mut fds = [rustix::event::PollFd::new(
                        &*input,
                        rustix::event::PollFlags::OUT,
                    )];
                    match rustix::event::poll(&mut fds, Some(&timeout)) {
                        Ok(_) | Err(rustix::io::Errno::INTR) => {}
                        Err(_) => return Err(ClipboardFailure::TransferWrite),
                    }
                }
                Err(_) => return Err(ClipboardFailure::TransferWrite),
            }
        }
    }
    Ok(())
}

fn write_control(input: &Mutex<ChildStdin>, control: &EditorControl) -> Result<(), String> {
    let mut input = input.lock().map_err(|_| "egui input lock poisoned")?;
    // Batch JSON tokens so startup messages do not fill socket bookkeeping.
    let mut buffered = std::io::BufWriter::with_capacity(8_192, &mut *input);
    serde_json::to_writer(&mut buffered, control)
        .map_err(|error| format!("could not encode egui toolbar state: {error}"))?;
    buffered
        .write_all(b"\n")
        .and_then(|()| buffered.flush())
        .map_err(|error| format!("could not send egui toolbar state: {error}"))
}

struct ToolbarReaderExit {
    sender: mpsc::Sender<ToolbarReport>,
    wake: EventNotifier,
}

impl Drop for ToolbarReaderExit {
    fn drop(&mut self) {
        let _ = self.sender.send(ToolbarReport::Stopped);
        self.wake.notify();
    }
}

fn read_reports(
    mut input: BufReader<FrameReader<UnixStream>>,
    sender: &mpsc::Sender<ToolbarReport>,
    pending: &Mutex<Option<PendingExport>>,
    header_limit: &AtomicUsize,
    wake: &EventNotifier,
) -> Result<(), String> {
    loop {
        let header_limit = header_limit.load(Ordering::Acquire);
        let mut line = String::new();
        // Commands never contain pixels. Bound malformed headers before allocating.
        if input
            .by_ref()
            .take(
                u64::try_from(header_limit)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
            )
            .read_line(&mut line)
            .map_err(|error| error.to_string())?
            == 0
        {
            return Ok(());
        }
        if line.len() > header_limit || !line.ends_with('\n') {
            return Err("oversized egui command".to_owned());
        }
        let command: EditorCommand =
            serde_json::from_str(&line).map_err(|error| error.to_string())?;
        match command {
            EditorCommand::ExportReady {
                shared,
                request_id,
                width,
                height,
            } => {
                let expected = pending
                    .lock()
                    .expect("export lock poisoned")
                    .take()
                    .ok_or("unsolicited egui render")?;
                if (request_id, width, height)
                    != (expected.request_id, expected.width, expected.height)
                {
                    let _ = expected.reply.send(Err(
                        "egui render metadata did not match the request".to_owned(),
                    ));
                    return Err("invalid egui render metadata".to_owned());
                }
                let byte_len = u64::from(width)
                    .checked_mul(u64::from(height))
                    .and_then(|n| n.checked_mul(4))
                    .ok_or("egui render size overflow")?;
                if shared {
                    let fd = input.get_mut().take_frame().map_err(|e| e.to_string())?;
                    if expected.cancel.load(Ordering::Acquire) {
                        continue;
                    }
                    let len = usize::try_from(byte_len).map_err(|e| e.to_string())?;
                    let pixels = cookie_cutter_shared_memory::SharedPixels::from_fd(fd, len, len)
                        .map_err(|e| format!("invalid shared egui frame: {e}"))?;
                    let image = Image::from_shared_rgba(width, height, pixels)
                        .map_err(|e| e.to_string())?;
                    let _ = expected.reply.send(Ok(RenderReply {
                        image,
                        _memory: expected.memory,
                    }));
                    continue;
                }
                if expected.cancel.load(Ordering::Acquire) {
                    let copied =
                        std::io::copy(&mut input.by_ref().take(byte_len), &mut std::io::sink())
                            .map_err(|error| error.to_string())?;
                    if copied != byte_len {
                        return Err("truncated cancelled egui render".to_owned());
                    }
                    continue;
                }
                let mut image =
                    Image::transparent(width, height).map_err(|error| error.to_string())?;
                let result = input
                    .read_exact(image.as_rgba_mut())
                    .map(|()| RenderReply {
                        image,
                        _memory: expected.memory,
                    })
                    .map_err(|error| format!("truncated egui render: {error}"));
                let failed = result.is_err();
                let _ = expected.reply.send(result);
                if failed {
                    return Err("truncated egui render".to_owned());
                }
            }
            EditorCommand::ExportFailed { request_id, reason } => {
                let expected = pending
                    .lock()
                    .expect("export lock poisoned")
                    .take()
                    .ok_or("unsolicited egui render failure")?;
                if expected.request_id != request_id {
                    return Err("invalid egui render failure correlation".to_owned());
                }
                let _ = expected.reply.send(Err(reason));
            }
            command => {
                sender
                    .send(ToolbarReport::Command(Box::new(command)))
                    .map_err(|error| error.to_string())?;
                wake.notify();
            }
        }
    }
}

fn send_output_frame<W: AsFd + Write>(
    input: &mut W,
    output: &cookie_cutter_render::CapturedOutput,
    budget: &ImageMemoryBudget,
) -> Result<u64, String> {
    let mut reused_bytes = 0;
    let oriented;
    let _oriented_memory;
    let (pixels, width, height) = if output.snapshot.transform == OutputTransform::Normal {
        (
            output.image.as_rgba(),
            output.image.width(),
            output.image.height(),
        )
    } else {
        let bytes = protected_mapping_allocation_bytes(output.image.as_rgba().len() as u64)
            .ok_or("egui orientation memory overflow")?;
        _oriented_memory = budget
            .try_reserve(bytes)
            .map_err(|error| error.to_string())?;
        oriented = orient_capture_for_ui(output)?;
        let width = if output.snapshot.transform.swaps_axes() {
            output.image.height()
        } else {
            output.image.width()
        };
        let height = if output.snapshot.transform.swaps_axes() {
            output.image.width()
        } else {
            output.image.height()
        };
        (oriented.as_slice(), width, height)
    };
    let control = EditorControl::CanvasSharedFrame {
        output_name: output.snapshot.stable_id.clone(),
        width,
        height,
        byte_len: pixels.len(),
        known_opaque: output.image.known_opaque(),
    };
    let copied_frame;
    let frame = if output.snapshot.transform == OutputTransform::Normal
        && let Some(fd) = output.image.shared_frame_fd()
    {
        reused_bytes = pixels.len() as u64;
        fd
    } else {
        copied_frame = cookie_cutter_shared_memory::seal_pixels(pixels)
            .map_err(|error| format!("could not create shared egui frame: {error}"))?;
        copied_frame.as_fd()
    };
    let mut header = serde_json::to_vec(&control)
        .map_err(|error| format!("could not encode egui canvas frame: {error}"))?;
    header.push(b'\n');
    send_frame(input, &header, frame)
        .map_err(|error| format!("could not send shared egui frame: {error}"))?;
    Ok(reused_bytes)
}

// Match the bootstrap's document-bearing outputs. Imported images leave the
// other monitors toolbar-only; their internal placeholders are never sent.
fn canvas_sources(
    capture: &PreparedCapture,
) -> impl Iterator<Item = &cookie_cutter_render::CapturedOutput> {
    capture.outputs.iter().filter(|output| {
        capture.presentations.iter().any(|presentation| {
            presentation.output_name == output.snapshot.stable_id
                && presentation.document_rect.is_some()
        })
    })
}

// Keep the original capture lease alive while egui can retain its mapped pages.
// Only transformed or ordinary owned images need an additional allocation.
fn reserve_frame_handoff(
    capture: &PreparedCapture,
    budget: &ImageMemoryBudget,
) -> Result<Vec<ImageMemoryReservation>, String> {
    let mut leases = Vec::new();
    let original = capture.memory_reservation();
    if let Some(lease) = &original
        && (!budget.owns(lease) || lease.bytes() < capture.image_bytes())
    {
        return Err("capture frame memory lease does not cover this capture".to_owned());
    }
    let mut additional = 0_u64;
    let mut reuse = false;
    for output in canvas_sources(capture) {
        let shared = output.snapshot.transform == OutputTransform::Normal
            && output.image.shared_frame_fd().is_some();
        reuse |= shared;
        if !shared || original.is_none() {
            additional = additional
                .checked_add(
                    protected_mapping_allocation_bytes(output.image.as_rgba().len() as u64)
                        .ok_or("egui frame memory overflow")?,
                )
                .ok_or("egui frame memory overflow")?;
        }
    }
    if reuse && let Some(lease) = original {
        leases.push(lease);
    }
    if additional != 0 {
        leases.push(
            budget
                .try_reserve(additional)
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(leases)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "coordinates are explicitly floored and clamped to the validated u32 capture bounds"
)]
fn orient_capture_for_ui(output: &cookie_cutter_render::CapturedOutput) -> Result<Vec<u8>, String> {
    let source_width = output.image.width();
    let source_height = output.image.height();
    let target_width = if output.snapshot.transform.swaps_axes() {
        source_height
    } else {
        source_width
    };
    let target_height = if output.snapshot.transform.swaps_axes() {
        source_width
    } else {
        source_height
    };
    let byte_len = usize::try_from(target_width)
        .ok()
        .and_then(|width| {
            usize::try_from(target_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "egui canvas frame dimensions overflow the address space".to_owned())?;
    let mut target = vec![0_u8; byte_len];
    let global_to_capture = output
        .snapshot
        .global_to_capture()
        .map_err(|error| format!("could not orient egui canvas frame: {error}"))?;
    let logical = output.snapshot.logical_rect;
    for target_y in 0..target_height {
        let logical_y = logical.min.y
            + (f64::from(target_y) + 0.5) * logical.height() / f64::from(target_height);
        for target_x in 0..target_width {
            let logical_x = logical.min.x
                + (f64::from(target_x) + 0.5) * logical.width() / f64::from(target_width);
            let source = global_to_capture
                .transform_point(Point::<GlobalLogical>::new(logical_x, logical_y));
            let source_x = source.x.floor().clamp(0.0, f64::from(source_width - 1)) as u32;
            let source_y = source.y.floor().clamp(0.0, f64::from(source_height - 1)) as u32;
            let source_offset = pixel_offset(source_x, source_y, source_width)?;
            let target_offset = pixel_offset(target_x, target_y, target_width)?;
            target[target_offset..target_offset + 4]
                .copy_from_slice(&output.image.as_rgba()[source_offset..source_offset + 4]);
        }
    }
    Ok(target)
}

fn pixel_offset(x: u32, y: u32, width: u32) -> Result<usize, String> {
    let pixels = u64::from(y)
        .checked_mul(u64::from(width))
        .and_then(|row| row.checked_add(u64::from(x)))
        .and_then(|index| index.checked_mul(4))
        .ok_or_else(|| "egui canvas pixel offset overflowed".to_owned())?;
    usize::try_from(pixels)
        .map_err(|error| format!("egui canvas pixel offset is too large: {error}"))
}

impl Drop for PresentationProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod render_tests {
    use super::{
        EditorCommand, EventNotifier, PendingExport, RenderReply, ToolbarReaderExit, ToolbarReport,
        read_reports,
    };
    use cookie_cutter_core::ImageMemoryBudget;
    use std::{
        io::Write as _,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
    };

    fn inline_reports(bytes: &[u8]) -> super::BufReader<super::FrameReader<super::UnixStream>> {
        let (mut sender, reader) = super::UnixStream::pair().unwrap();
        sender.write_all(bytes).unwrap();
        super::BufReader::new(super::FrameReader::new(reader))
    }

    fn shared_capture(budget: &ImageMemoryBudget) -> crate::PreparedCapture {
        let mut builder = cookie_cutter_shared_memory::FrameBuilder::new(4).unwrap();
        builder.as_mut_slice().copy_from_slice(&[10, 20, 30, 255]);
        let image = cookie_cutter_render::Image::from_shared_rgba_with_opacity(
            1,
            1,
            builder.finish().unwrap(),
            true,
        )
        .unwrap();
        let snapshot = cookie_cutter_core::OutputSnapshot::new(
            "test",
            cookie_cutter_core::Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap(),
            1,
            1,
            cookie_cutter_core::OutputTransform::Normal,
            120,
            cookie_cutter_core::ColorDescription::Srgb,
        )
        .unwrap();
        crate::PreparedCapture {
            backend: cookie_cutter_wayland::CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: std::time::Duration::ZERO,
            presentations: vec![crate::capture::CapturePresentation {
                output_name: snapshot.stable_id.clone(),
                logical_rect: snapshot.logical_rect,
                document_rect: Some(snapshot.logical_rect),
            }],
            outputs: vec![cookie_cutter_render::CapturedOutput::new(snapshot, image).unwrap()],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: None,
            memory_reservation: Some(budget.try_reserve(65_536).unwrap()),
        }
    }

    #[test]
    fn toolbar_only_outputs_do_not_send_or_reserve_placeholder_frames() {
        let budget = ImageMemoryBudget::new(65_536);
        let mut capture = shared_capture(&budget);
        assert_eq!(super::canvas_sources(&capture).count(), 1);
        capture.presentations[0].document_rect = None;
        assert_eq!(super::canvas_sources(&capture).count(), 0);
        assert!(
            super::reserve_frame_handoff(&capture, &budget)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn shared_handoff_holds_one_charge_until_both_owners_release() {
        let budget = ImageMemoryBudget::new(65_536);
        let capture = shared_capture(&budget);
        let leases = super::reserve_frame_handoff(&capture, &budget).unwrap();
        assert_eq!(budget.in_use(), 65_536);
        assert!(super::reserve_frame_handoff(&capture, &ImageMemoryBudget::new(65_536)).is_err());
        drop(capture);
        assert_eq!(budget.in_use(), 65_536);
        drop(leases);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn handoff_reuses_only_untransformed_shared_pixels() {
        use std::io::BufRead;
        use std::os::fd::AsFd;
        for mode in 0..4 {
            let budget = ImageMemoryBudget::new(4 * 65_536);
            let mut capture = shared_capture(&budget);
            if mode == 1 {
                capture.outputs[0].snapshot.transform =
                    cookie_cutter_core::OutputTransform::Rotate180;
            } else if mode == 2 {
                capture.outputs[0].image = capture.outputs[0].image.clone();
            } else if mode == 3 {
                capture.outputs[0].image.as_rgba_mut()[3] = 128;
            }
            let original = capture.outputs[0]
                .image
                .shared_frame_fd()
                .map(|fd| rustix::fs::fstat(fd).unwrap());
            let leases = super::reserve_frame_handoff(&capture, &budget).unwrap();
            assert_eq!(budget.in_use(), if mode == 0 { 65_536 } else { 2 * 65_536 });
            let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
            let reused =
                super::send_output_frame(&mut writer, &capture.outputs[0], &budget).unwrap();
            assert_eq!(reused, if mode == 0 { 4 } else { 0 });
            let mut reader = std::io::BufReader::new(
                cookie_cutter_editor_protocol::frame_transport::FrameReader::new(reader),
            );
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let parsed =
                serde_json::from_str::<cookie_cutter_editor_protocol::EditorControl>(&header)
                    .unwrap();
            if let cookie_cutter_editor_protocol::EditorControl::CanvasSharedFrame {
                known_opaque,
                ..
            } = &parsed
            {
                assert_eq!(*known_opaque, mode != 3);
            }
            assert!(matches!(
                parsed,
                cookie_cutter_editor_protocol::EditorControl::CanvasSharedFrame {
                    width: 1,
                    height: 1,
                    byte_len: 4,
                    ..
                }
            ));
            let fd = reader.get_mut().take_frame().unwrap();
            let received = rustix::fs::fstat(fd.as_fd()).unwrap();
            if let Some(original) = original {
                assert_eq!(
                    original.st_ino == received.st_ino && original.st_dev == received.st_dev,
                    mode == 0
                );
            }
            drop(capture);
            let mapping = cookie_cutter_shared_memory::SharedPixels::from_fd(fd, 4, 4).unwrap();
            assert_eq!(
                mapping.as_ref(),
                &[10, 20, 30, if mode == 3 { 128 } else { 255 }]
            );
            drop(mapping);
            drop(leases);
            assert_eq!(budget.in_use(), 0);
        }
    }

    #[test]
    fn toolbar_report_is_queued_before_notification() {
        let (sender, commands) = mpsc::channel();
        let commands = Arc::new(Mutex::new(commands));
        let observed = Arc::clone(&commands);
        let wake = EventNotifier::new(move || {
            assert!(matches!(observed.lock().unwrap().try_recv().unwrap(),
                ToolbarReport::Command(command) if matches!(*command, EditorCommand::Ready)));
        });
        let mut bytes = serde_json::to_vec(&EditorCommand::Ready).unwrap();
        bytes.push(b'\n');
        read_reports(
            inline_reports(&bytes),
            &sender,
            &Mutex::new(None),
            &AtomicUsize::new(1024),
            &wake,
        )
        .unwrap();
        assert!(commands.lock().unwrap().try_recv().is_err());
    }

    #[test]
    fn reader_exit_queues_termination_before_waking_even_on_panic() {
        for panic in [false, true] {
            let (sender, commands) = mpsc::channel();
            let commands = Arc::new(Mutex::new(commands));
            let observed = Arc::clone(&commands);
            let notified = Arc::new(AtomicBool::new(false));
            let worker_notified = Arc::clone(&notified);
            let wake = EventNotifier::new(move || {
                assert!(matches!(
                    observed.lock().unwrap().try_recv().unwrap(),
                    ToolbarReport::Stopped
                ));
                worker_notified.store(true, Ordering::Release);
            });
            let thread = std::thread::spawn(move || {
                let _exit = ToolbarReaderExit { sender, wake };
                assert!(!panic, "synthetic reader panic");
            });
            assert_eq!(thread.join().is_err(), panic);
            assert!(notified.load(Ordering::Acquire));
        }
    }

    fn pending(
        cancelled: bool,
    ) -> (
        Mutex<Option<PendingExport>>,
        mpsc::Receiver<Result<RenderReply, String>>,
        ImageMemoryBudget,
    ) {
        let budget = ImageMemoryBudget::new(1_048_576);
        let (reply, receiver) = mpsc::channel();
        let pending = PendingExport {
            request_id: 7,
            width: 2,
            height: 1,
            memory: budget.try_reserve(65_536).unwrap(),
            cancel: Arc::new(AtomicBool::new(cancelled)),
            reply,
        };
        (Mutex::new(Some(pending)), receiver, budget)
    }

    fn ready(id: u64, width: u32, pixels: &[u8]) -> Vec<u8> {
        let mut stream = serde_json::to_vec(&EditorCommand::ExportReady {
            shared: false,
            request_id: id,
            width,
            height: 1,
        })
        .unwrap();
        stream.push(b'\n');
        stream.extend_from_slice(pixels);
        stream.extend_from_slice(b"{\"kind\":\"ready\"}\n");
        stream
    }

    #[test]
    fn preview_reply_releases_the_shared_lease_before_finalization_splits_it() {
        use cookie_cutter_core::{
            CaptureRegion, ColorDescription, Config, EditorDocument, ExportPlanner, OutputSnapshot,
            OutputTransform, Rect,
        };
        use std::{
            io::{BufRead, BufReader, Write},
            os::{fd::OwnedFd, unix::net::UnixStream},
            process::ChildStdin,
            thread,
        };
        let config = Config::default();
        let output = OutputSnapshot::new(
            "test",
            Rect::from_xywh(0.0, 0.0, 4.0, 2.0).unwrap(),
            4,
            2,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let region = CaptureRegion::new(Rect::from_xywh(1.0, 0.0, 3.0, 2.0).unwrap()).unwrap();
        let plan = ExportPlanner::new(&config.limits)
            .plan(&[region], &[output])
            .unwrap();
        let budget = ImageMemoryBudget::new(1_048_576);
        let mut memory = budget.try_reserve(65_536).unwrap();
        let (client, mut helper) = UnixStream::pair().unwrap();
        let input = Arc::new(Mutex::new(ChildStdin::from(OwnedFd::from(
            client.try_clone().unwrap(),
        ))));
        let pending = Arc::new(Mutex::new(None));
        let reader_pending = Arc::clone(&pending);
        let (sender, _commands) = mpsc::channel();
        let reader = thread::spawn(move || {
            let result = read_reports(
                BufReader::new(super::FrameReader::new(client)),
                &sender,
                &reader_pending,
                &AtomicUsize::new(65536),
                &EventNotifier::default(),
            );
            if let Some(pending) = reader_pending.lock().unwrap().take() {
                let _ = pending
                    .reply
                    .send(Err("synthetic helper disconnected".to_owned()));
            }
            result
        });
        let helper = thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(helper.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let super::EditorControl::RenderExport { request } =
                serde_json::from_str(&line).unwrap()
            else {
                panic!("expected export")
            };
            serde_json::to_writer(
                &mut helper,
                &EditorCommand::ExportReady {
                    shared: false,
                    request_id: request.request_id,
                    width: request.width,
                    height: request.height,
                },
            )
            .unwrap();
            helper.write_all(b"\n").unwrap();
            helper.write_all(&[30_u8, 60, 90, 255].repeat(6)).unwrap();
        });
        let preview = super::PreviewRenderClient { input, pending };
        let image = preview
            .render(
                1,
                &plan,
                &EditorDocument::from_config(&config).unwrap(),
                &memory,
                &Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
        let _retained = memory
            .try_split_off(image.allocation_bytes() as u64)
            .unwrap();
        helper.join().unwrap();
        reader.join().unwrap().unwrap();
    }

    #[test]
    fn binary_pixels_are_framed_without_consuming_the_next_command_and_keep_their_lease() {
        let (pending, reply, budget) = pending(false);
        let (sender, commands) = mpsc::channel();
        let pixels = [b'\n', b'{', b'}', 255, 10, 20, 30, 128];
        read_reports(
            inline_reports(&ready(7, 2, &pixels)),
            &sender,
            &pending,
            &AtomicUsize::new(1024),
            &EventNotifier::default(),
        )
        .unwrap();
        let reply = reply.recv().unwrap().unwrap();
        assert_eq!(reply.image.as_rgba(), pixels);
        assert!(
            matches!(commands.recv().unwrap(), ToolbarReport::Command(command) if matches!(*command, EditorCommand::Ready))
        );
        assert_eq!(budget.in_use(), 65_536);
        drop(reply);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn sealed_export_checks_size_and_keeps_the_next_report_after_cancellation() {
        use std::os::fd::AsFd;
        for (cancel, len) in [(false, 8), (true, 8), (false, 7)] {
            let (pending, reply, budget) = pending(cancel);
            let (sender, commands) = mpsc::channel();
            let (mut writer, reader) = super::UnixStream::pair().unwrap();
            let fd = cookie_cutter_shared_memory::seal_pixels(&vec![35; len]).unwrap();
            let mut header = serde_json::to_vec(&EditorCommand::ExportReady {
                request_id: 7,
                width: 2,
                height: 1,
                shared: true,
            })
            .unwrap();
            header.push(b'\n');
            super::send_frame(&mut writer, &header, fd.as_fd()).unwrap();
            writer.write_all(b"{\"kind\":\"ready\"}\n").unwrap();
            drop(writer);
            let result = read_reports(
                super::BufReader::new(super::FrameReader::new(reader)),
                &sender,
                &pending,
                &AtomicUsize::new(1024),
                &EventNotifier::default(),
            );
            if len == 8 {
                result.unwrap();
                assert!(
                    matches!(commands.recv().unwrap(), ToolbarReport::Command(command) if matches!(*command, EditorCommand::Ready))
                );
                if cancel {
                    assert!(reply.recv().is_err());
                } else {
                    let image = reply.recv().unwrap().unwrap().image;
                    assert_eq!(image.as_rgba(), &[35; 8]);
                    assert_eq!(
                        rustix::fs::fstat(image.shared_frame_fd().unwrap())
                            .unwrap()
                            .st_ino,
                        rustix::fs::fstat(&fd).unwrap().st_ino
                    );
                }
            } else {
                assert!(result.is_err());
                assert!(reply.recv().is_err());
            }
            assert_eq!(budget.in_use(), 0);
        }
    }

    #[test]
    fn unexpected_or_oversized_render_metadata_is_rejected_before_pixel_allocation() {
        for (id, width) in [(8, 2), (7, u32::MAX)] {
            let (pending, reply, budget) = pending(false);
            let (sender, _) = mpsc::channel();
            assert!(
                read_reports(
                    inline_reports(&ready(id, width, &[])),
                    &sender,
                    &pending,
                    &AtomicUsize::new(1024),
                    &EventNotifier::default(),
                )
                .is_err()
            );
            assert!(reply.recv().unwrap().is_err());
            assert_eq!(budget.in_use(), 0);
        }
    }

    #[test]
    fn cancelled_pixels_are_drained_without_retaining_an_image() {
        let (pending, reply, budget) = pending(true);
        let (sender, commands) = mpsc::channel();
        read_reports(
            inline_reports(&ready(7, 2, &[0; 8])),
            &sender,
            &pending,
            &AtomicUsize::new(1024),
            &EventNotifier::default(),
        )
        .unwrap();
        assert!(reply.recv().is_err());
        assert_eq!(budget.in_use(), 0);
        assert!(
            matches!(commands.recv().unwrap(), ToolbarReport::Command(command) if matches!(*command, EditorCommand::Ready))
        );
    }

    #[test]
    fn truncated_pixels_fail_the_request_and_release_memory() {
        let (pending, reply, budget) = pending(false);
        let (sender, _) = mpsc::channel();
        let mut bytes = serde_json::to_vec(&EditorCommand::ExportReady {
            shared: false,
            request_id: 7,
            width: 2,
            height: 1,
        })
        .unwrap();
        bytes.extend_from_slice(b"\n123");
        assert!(
            read_reports(
                inline_reports(&bytes),
                &sender,
                &pending,
                &AtomicUsize::new(1024),
                &EventNotifier::default(),
            )
            .is_err()
        );
        assert!(reply.recv().unwrap().is_err());
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn helper_render_failure_wakes_the_worker() {
        let (pending, reply, budget) = pending(false);
        let (sender, _) = mpsc::channel();
        let mut bytes = serde_json::to_vec(&EditorCommand::ExportFailed {
            request_id: 7,
            reason: "renderer unavailable".to_owned(),
        })
        .unwrap();
        bytes.push(b'\n');
        read_reports(
            inline_reports(&bytes),
            &sender,
            &pending,
            &AtomicUsize::new(1024),
            &EventNotifier::default(),
        )
        .unwrap();
        assert_eq!(reply.recv().unwrap().unwrap_err(), "renderer unavailable");
        assert_eq!(budget.in_use(), 0);
    }
}

#[cfg(test)]
mod clipboard_write_tests {
    use super::*;
    use cookie_cutter_wayland::ClipboardFailure;

    fn stalled_input() -> (Mutex<ChildStdin>, UnixStream) {
        let (writer, reader) = UnixStream::pair().unwrap();
        (Mutex::new(ChildStdin::from(OwnedFd::from(writer))), reader)
    }

    #[test]
    fn stalled_clipboard_reader_has_one_absolute_write_deadline() {
        let (input, _unread) = stalled_input();
        let bytes = vec![0; 4 * 1024 * 1024];
        let started = Instant::now();
        assert_eq!(
            write_clipboard_png(
                &input,
                7,
                &bytes,
                &AtomicBool::new(false),
                started + Duration::from_millis(40)
            ),
            Err(ClipboardFailure::TransferTimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn cancellation_interrupts_stalled_write_and_contended_input_lock() {
        let bytes = vec![0; 4 * 1024 * 1024];
        for contended in [false, true] {
            let (input, _unread) = stalled_input();
            let cancel = Arc::new(AtomicBool::new(false));
            let flag = cancel.clone();
            let signal = thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                flag.store(true, Ordering::Release);
            });
            let _held = contended.then(|| input.lock().unwrap());
            let started = Instant::now();
            assert_eq!(
                write_clipboard_png(&input, 7, &bytes, &cancel, started + Duration::from_secs(5)),
                Err(ClipboardFailure::TransferCancelled)
            );
            assert!(started.elapsed() < Duration::from_secs(1));
            signal.join().unwrap();
        }
    }
}
