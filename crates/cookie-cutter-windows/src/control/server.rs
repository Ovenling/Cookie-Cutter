//! The resident serializes requests and the lifecycle of one on-demand editor.
//! The acceptor and the import/ready worker may block, the owner loop never
//! waits on an image transfer. With no editor it sleeps until a request arrives.

use crate::control::{
    IMAGE_LIMIT, Request, Response, STARTUP_LIMIT, Status, VERSION, read_message, socket_path,
    write_message,
};
use ovenling_hotkeys::{Binding, Event as HotkeyEvent, Listener};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    process::{self, Child, Command, Stdio},
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use uds_windows::{UnixListener, UnixStream};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WAIT_OBJECT_0},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        },
        Threading::{INFINITE, WaitForSingleObject},
    },
    UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    },
};

#[path = "session.rs"]
mod session;

enum Event {
    Command(Request, Arc<UnixStream>),
    Capture,
    HotkeysLost(String),
    Ready(u32),
    Ended(u32),
    Cancel,
    Stop,
}

#[derive(Default)]
struct Hotkeys {
    listener: Option<Listener>,
    count: usize,
    error: Option<String>,
}

impl Hotkeys {
    fn reload(&mut self, tx: &SyncSender<Event>) -> Result<(), String> {
        let result = cookie_cutter_windows_config::load_config()
            .and_then(|config| self.bind(tx, &config.capture_hotkeys()))
            // A TOML diagnostic can include an entire invalid source line.
            // Leave room for JSON escaping in the bounded status response.
            .map_err(|reason| reason.chars().take(1024).collect::<String>());
        self.error = result.as_ref().err().cloned();
        result
    }

    fn bind(&mut self, tx: &SyncSender<Event>, keys: &[Binding]) -> Result<(), String> {
        if keys.is_empty() {
            self.listener = None;
        } else if let Some(listener) = self.listener.as_mut() {
            // A rejected rebind keeps the previously active keys and count.
            listener.set(keys)?;
        } else {
            let events = tx.clone();
            let mut listener = Listener::start("ing.ovenl.cookie_cutter", move |key| {
                let event = match key {
                    HotkeyEvent::Pressed(_) => Event::Capture,
                    HotkeyEvent::Released(_) => return,
                    HotkeyEvent::Revoked(_, message) | HotkeyEvent::Disconnected(message) => {
                        Event::HotkeysLost(message)
                    }
                };
                // The owner may be waiting for this thread to rebind or stop.
                // Never block the Windows message pump on a full command queue.
                let _ = events.try_send(event);
            })?;
            listener.set(keys)?;
            self.listener = Some(listener);
        }
        self.count = keys.len();
        Ok(())
    }
}

struct Endpoint {
    _lock: File,
    path: PathBuf,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn receive(mut peer: UnixStream) -> io::Result<Event> {
    peer.set_read_timeout(Some(Duration::from_secs(3)))?;
    peer.set_write_timeout(Some(Duration::from_secs(2)))?;
    peer.write_all(VERSION)?;
    peer.write_all(&process::id().to_le_bytes())?;
    let request = read_message(&mut peer)?;
    if let Request::Import { size } = &request
        && !(1..=IMAGE_LIMIT).contains(size)
    {
        return Err(io::Error::other("invalid import size"));
    }
    Ok(Event::Command(request, Arc::new(peer)))
}

fn listen(tx: SyncSender<Event>) -> io::Result<Option<Endpoint>> {
    let path = socket_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    // No other instance can own this session's socket while we hold the lock.
    if let Err(error) = fs::remove_file(&path)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    let listener = UnixListener::bind(&path)?;
    let endpoint = Endpoint { _lock: lock, path };
    thread::Builder::new()
        .name("cc-control".into())
        .spawn(move || {
            for peer in listener.incoming() {
                match peer {
                    Ok(peer) => {
                        if let Ok(command) = receive(peer)
                            && tx.send(command).is_err()
                        {
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(Event::Stop);
        })?;
    Ok(Some(endpoint))
}

// The editor must not survive a daemon crash. Children launched by the
// editor (e.g. Rolling Pin) have their own lifetimes outside this job.
fn editor_job() -> io::Result<OwnedHandle> {
    // SAFETY: unnamed job, default descriptor and no inherited handles.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: we own the handle returned by CreateJobObjectW exactly once.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    // SAFETY: limits has exactly the layout requested and outlives the call.
    if unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

struct Editor {
    child: Child,
    _job: OwnedHandle,
    reply: Option<Arc<UnixStream>>,
    wait: bool,
    deadline: Option<Instant>,
}

impl Editor {
    fn launch(
        tx: SyncSender<Event>,
        image: Option<(Arc<UnixStream>, u32)>,
        wait: bool,
    ) -> io::Result<Self> {
        session::require_unlocked()?;
        let job = editor_job()?;
        let mut command =
            Command::new(env::current_exe()?.with_file_name("cookie-cutter-editor.exe"));
        if let Some((peer, _)) = &image {
            command.arg("--stdin").stdin(Stdio::piped());
            peer.set_read_timeout(Some(Duration::from_secs(10)))?;
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        // SAFETY: both handles are live and belong to this launch.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let reason = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
        let process = child.as_handle().try_clone_to_owned()?;
        let pid = child.id();
        // SAFETY: we just created the child. The OS enforces foreground rights.
        unsafe { AllowSetForegroundWindow(pid) };
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        thread::Builder::new()
            .name("cc-editor".into())
            .spawn(move || {
                let launch = || -> io::Result<()> {
                    if let Some((stream, size)) = image {
                        let mut pipe = stdin.unwrap();
                        write_message(stream.as_ref(), &Response::SendImage)?;
                        let expected = u64::from(size);
                        let mut input = stream.as_ref().take(expected);
                        if io::copy(&mut input, &mut pipe)? != expected {
                            return Err(io::Error::other("truncated image import"));
                        }
                        // Closing the pipe delivers EOF to the editor before READY.
                    }
                    let mut ready = [0; 6];
                    stdout.read_exact(&mut ready)?;
                    if ready != *b"READY\n" {
                        return Err(io::Error::other("unrecognized editor handshake"));
                    }
                    Ok(())
                };
                if launch().is_ok() && tx.send(Event::Ready(pid)).is_ok() {
                    // SAFETY: process is a private duplicate of this child's handle.
                    unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
                }
                let _ = tx.send(Event::Ended(pid));
            })?;
        Ok(Self {
            child,
            _job: job,
            deadline: Some(Instant::now() + STARTUP_LIMIT),
            reply: None,
            wait,
        })
    }

    fn ready(&mut self) {
        self.deadline = None;
        if let Some(peer) = &self.reply {
            let _ = write_message(peer.as_ref(), &Response::Editing);
        }
        if !self.wait {
            self.reply = None;
        }
    }

    fn finish(mut self, response: Response) {
        if let Some(peer) = self.reply.take() {
            let _ = write_message(peer.as_ref(), &response);
        }
    }

    fn ended(mut self) {
        // A closed pipe before READY means startup failed. The job owner
        // also terminates any child still blocked after a failed transfer.
        let result = if self.deadline.is_some() {
            Response::Failed(
                "could not open the editor; check configuration, display and image format".into(),
            )
        } else {
            match self.child.try_wait() {
                Ok(Some(status)) if status.success() => Response::Finished,
                Ok(Some(status)) if status.code() == Some(2) => Response::Cancelled,
                _ => Response::Failed("editor exited unexpectedly".into()),
            }
        };
        self.finish(result);
    }

    fn cancel(mut self, reason: Response) {
        unsafe extern "system" fn close(hwnd: HWND, pid: LPARAM) -> i32 {
            let mut owner = 0;
            // SAFETY: hwnd is supplied by EnumWindows. Only the exact child
            // owned by this session may receive a close request.
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
                if owner == pid as u32 {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
            1
        }
        // SAFETY: the callback takes an integer PID (no borrowed memory), and
        // child keeps the process handle and PID valid throughout the wait.
        let result = unsafe {
            EnumWindows(Some(close), self.child.id() as LPARAM);
            WaitForSingleObject(self.child.as_raw_handle(), 1500)
        };
        if result != WAIT_OBJECT_0 {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        self.finish(reason);
    }
}

fn status(active: Option<&Editor>, hotkeys: &Hotkeys) -> Response {
    let state = match active {
        None => "idle",
        Some(editor) if editor.deadline.is_some() => "capturing",
        Some(_) => "editing",
    };
    Response::Status(Status {
        running: true,
        state: state.into(),
        pid: Some(process::id()),
        editor_pid: active.map(|e| e.child.id()),
        backend: "win32".into(),
        capture_hotkeys: hotkeys.count,
        hotkey_error: hotkeys.error.clone(),
    })
}

pub fn serve() -> io::Result<()> {
    use ovenling_tray::{Action, Tray, launch};
    let (tx, rx) = mpsc::sync_channel(16);
    let Some(_endpoint) = listen(tx.clone())? else {
        return Ok(());
    };
    session::watch(tx.clone())?;
    let _tray = Tray::start(
        "Cookie Cutter",
        "ing.ovenl.cookie_cutter",
        "Capture screenshot",
        include_bytes!("../../../../assets/icons/32x32/cookie-cutter.png"),
        |action| match action {
            Action::Primary => launch("cookie-cutter", &["capture"], action),
            Action::Settings | Action::About => launch("cookie-cutter-settings", &[], action),
            Action::Quit => launch("cookie-cutter", &["quit"], action),
        },
    );

    // Keep CLI capture and Settings available even if another application
    // already owns a configured key. Status and explicit reload report why.
    let mut hotkeys = Hotkeys::default();
    let _ = hotkeys.reload(&tx);
    let mut active: Option<Editor> = None;
    loop {
        let event = match active.as_ref().and_then(|e| e.deadline) {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    active
                        .take()
                        .unwrap()
                        .cancel(Response::Failed("editor startup timed out".into()));
                    continue;
                }
                match rx.recv_timeout(remaining) {
                    Ok(event) => event,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(event) => event,
                Err(_) => break,
            },
        };
        match event {
            Event::Capture => {
                if active.is_none() && hotkeys.listener.is_some() {
                    // Use the same session lock check and editor job as CLI
                    // capture. A hotkey has no socket to acknowledge.
                    active = Editor::launch(tx.clone(), None, false).ok();
                }
            }
            Event::HotkeysLost(message) => {
                hotkeys = Hotkeys {
                    error: Some(message),
                    ..Default::default()
                };
            }
            Event::Ready(pid) => {
                if let Some(editor) = active.as_mut().filter(|e| e.child.id() == pid) {
                    editor.ready();
                }
            }
            Event::Ended(pid) => {
                if active.as_ref().is_some_and(|e| e.child.id() == pid) {
                    active.take().unwrap().ended();
                }
            }
            Event::Cancel => {
                if let Some(editor) = active.take() {
                    editor.cancel(Response::Cancelled);
                }
            }
            Event::Stop => break,
            Event::Command(command, peer) => {
                let reply = match command {
                    Request::Status => status(active.as_ref(), &hotkeys),
                    Request::Reload => match hotkeys.reload(&tx) {
                        Ok(()) => Response::Reloaded,
                        Err(reason) => Response::Failed(reason),
                    },
                    Request::Cancel => match active.take() {
                        Some(editor) => {
                            editor.cancel(Response::Cancelled);
                            Response::Cancelled
                        }
                        None => Response::Idle,
                    },
                    // Never discard work if a capture opened during the
                    // installer's executable-lock preflight.
                    Request::QuitIfIdle if active.is_some() => Response::Busy,
                    Request::Quit | Request::QuitIfIdle => {
                        if let Some(editor) = active.take() {
                            editor.cancel(Response::Cancelled);
                        }
                        let _ = write_message(peer.as_ref(), &Response::Stopped);
                        break;
                    }
                    Request::Capture { .. } | Request::Import { .. } if active.is_some() => {
                        Response::Busy
                    }
                    Request::Capture { .. } | Request::Import { .. } => {
                        let wait = matches!(command, Request::Capture { wait: true });
                        let image = match command {
                            Request::Import { size } => Some((Arc::clone(&peer), size)),
                            _ => None,
                        };
                        match Editor::launch(tx.clone(), image, wait) {
                            Ok(mut editor) => {
                                editor.reply = Some(peer);
                                active = Some(editor);
                                continue;
                            }
                            Err(error) => Response::Failed(error.to_string()),
                        }
                    }
                };
                let _ = write_message(peer.as_ref(), &reply);
            }
        }
    }
    if let Some(editor) = active {
        editor.cancel(Response::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_or_rejected_capture_shortcuts_leave_no_listener() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut hotkeys = Hotkeys::default();
        hotkeys.bind(&tx, &[]).unwrap();
        assert!(hotkeys.listener.is_none());
        // Windows reserves F12. The backend rejects it before registering
        // anything on the desktop running this test.
        let reserved = Binding {
            id: 1,
            chord: "F12".parse().unwrap(),
            description: "Capture".into(),
        };
        assert!(hotkeys.bind(&tx, &[reserved]).is_err());
        assert!(hotkeys.listener.is_none());
        assert_eq!(hotkeys.count, 0);
        assert!(rx.try_recv().is_err());
    }
}
