//! Short local commands shared by the Windows launcher, CLI and daemon.
//! All endpoints live inside the user's local profile and include the sign-in
//! session ID. No TCP listener, image paths, or shell commands are involved.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use uds_windows::UnixStream;
use windows_sys::Win32::{
    Foundation::{STILL_ACTIVE, WAIT_OBJECT_0},
    System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
    UI::WindowsAndMessaging::AllowSetForegroundWindow,
};

pub const IMAGE_LIMIT: u32 = 64 * 1024 * 1024;
pub const STARTUP_LIMIT: Duration = Duration::from_secs(30);
const MESSAGE_LIMIT: usize = 8192;
pub const VERSION: &[u8; 4] = b"CC01";

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Capture {
        wait: bool,
    },
    /// Exactly this many encoded bytes follow the control message.
    Import {
        size: u32,
    },
    Status,
    Reload,
    Cancel,
    Quit,
    QuitIfIdle,
}

impl Request {
    fn starts_editor(&self) -> bool {
        matches!(self, Self::Capture { .. } | Self::Import { .. })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub running: bool,
    pub state: String,
    pub pid: Option<u32>,
    pub editor_pid: Option<u32>,
    pub backend: String,
    pub capture_hotkeys: usize,
    pub hotkey_error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Status(Status),
    SendImage,
    Editing,
    Finished,
    Cancelled,
    Idle,
    Reloaded,
    Stopped,
    Busy,
    Failed(String),
}

pub fn socket_path() -> io::Result<PathBuf> {
    let directory = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("LOCALAPPDATA must be an absolute path"))?;
    let session = ovenling_windows::session_id()?;
    Ok(directory
        .join("ing.ovenl.cookie_cutter")
        .join(format!("cc-{session}.sock")))
}

pub fn write_message(mut writer: impl Write, value: &impl Serialize) -> io::Result<()> {
    let data = serde_json::to_vec(value)?;
    if data.len() > MESSAGE_LIMIT {
        return Err(io::Error::other("oversized control message"));
    }
    writer.write_all(&(data.len() as u32).to_le_bytes())?;
    writer.write_all(&data)
}

pub fn read_message<T: DeserializeOwned>(mut reader: impl Read) -> io::Result<T> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let size = u32::from_le_bytes(header) as usize;
    if !(1..=MESSAGE_LIMIT).contains(&size) {
        return Err(io::Error::other("invalid control message size"));
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

// Keep the resident independent of any inheritable handles supplied by the
// caller. In particular, it must not hold a PowerShell pipeline open.
fn start_daemon() -> io::Result<OwnedHandle> {
    let path = env::current_exe()?.with_file_name("cookie-cutterd.exe");
    ovenling_windows::start_background(&path)
}

fn connect(command: &Request) -> io::Result<Option<UnixStream>> {
    let path = socket_path()?;
    // Winsock may report a missing Unix-domain socket as WSAENETDOWN.
    match fs::symlink_metadata(&path) {
        Ok(_) => match UnixStream::connect(&path) {
            Ok(stream) => return Ok(Some(stream)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::AddrNotAvailable
                        | io::ErrorKind::NetworkDown
                ) => {}
            Err(e) => return Err(e),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Applying a first global shortcut needs a resident even before the
    // first capture. Other Settings changes can wait until normal startup.
    let enable_hotkeys = matches!(command, Request::Reload)
        && !cookie_cutter_windows_config::load_config()
            .map_err(io::Error::other)?
            .global_shortcuts
            .capture
            .is_empty();
    if !command.starts_editor() && !enable_hotkeys {
        return Ok(None);
    }
    let child = start_daemon()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(stream) = UnixStream::connect(&path) {
            return Ok(Some(stream));
        }
        let mut exit = 0;
        // SAFETY: child owns a live process handle. exit points to a DWORD.
        if unsafe { GetExitCodeProcess(child.as_raw_handle(), &mut exit) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // A concurrent launcher may have won the startup lock and not yet
        // bound the socket. A successful early exit is harmless in that case.
        if exit != STILL_ACTIVE as u32 && exit != 0 {
            return Err(io::Error::other("Cookie Cutter could not start its daemon"));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("Cookie Cutter did not start in time"));
        }
        thread::sleep(Duration::from_millis(30));
    }
}

pub fn request(command: Request, image: &[u8]) -> io::Result<Response> {
    if let Request::Import { size } = &command
        && (!(1..=IMAGE_LIMIT).contains(size) || *size as usize != image.len())
    {
        return Err(io::Error::other("invalid import size"));
    }
    let Some(mut stream) = connect(&command)? else {
        return Ok(match command {
            Request::Status => Response::Status(Status {
                running: false,
                state: "stopped".into(),
                pid: None,
                editor_pid: None,
                backend: "win32".into(),
                capture_hotkeys: 0,
                hotkey_error: None,
            }),
            Request::Cancel => Response::Idle,
            Request::Quit | Request::QuitIfIdle | Request::Reload => Response::Stopped,
            _ => Response::Failed("daemon is not running".into()),
        });
    };
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut hello = [0; 8];
    stream.read_exact(&mut hello)?;
    if &hello[..4] != VERSION {
        return Err(io::Error::other("incompatible Cookie Cutter daemon"));
    }
    let pid = u32::from_le_bytes(hello[4..].try_into().unwrap());
    if pid == 0 || pid == u32::MAX {
        return Err(io::Error::other("invalid daemon PID"));
    }
    if command.starts_editor() {
        // SAFETY: this is the PID returned by our local resident. The OS
        // decides whether the client is allowed to transfer foreground rights.
        unsafe { AllowSetForegroundWindow(pid) };
        stream.set_read_timeout(Some(STARTUP_LIMIT + Duration::from_secs(5)))?;
    }
    let stopping = if matches!(command, Request::Quit | Request::QuitIfIdle) {
        // SAFETY: only request synchronization. Wrap a successful handle once.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Some(unsafe { OwnedHandle::from_raw_handle(handle) })
    } else {
        None
    };
    write_message(&mut stream, &command)?;
    if matches!(command, Request::Import { .. }) {
        // A busy editor can refuse a second import without the client ever
        // sending the image, even if it is larger than the socket buffers.
        let ack = read_message(&mut stream)?;
        if !matches!(ack, Response::SendImage) {
            return Ok(ack);
        }
        stream.write_all(image)?;
    }
    let response = read_message(&mut stream)?;
    if matches!(response, Response::Editing) && matches!(command, Request::Capture { wait: true }) {
        stream.set_read_timeout(None)?;
        return read_message(&mut stream);
    }
    if let Some(handle) = stopping
        && matches!(response, Response::Stopped)
        // SAFETY: the process handle remains open for the entire wait.
        && unsafe { WaitForSingleObject(handle.as_raw_handle(), 3000) } != WAIT_OBJECT_0
    {
        return Err(io::Error::other("the daemon did not exit in time"));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_does_not_consume_image_bytes() {
        let mut bytes = vec![];
        write_message(&mut bytes, &Request::Import { size: 3 }).unwrap();
        bytes.extend(b"abc");
        let mut input = bytes.as_slice();
        assert!(matches!(
            read_message(&mut input),
            Ok(Request::Import { size: 3 })
        ));
        assert_eq!(input, b"abc");
    }

    #[test]
    fn malformed_and_oversized_commands_are_rejected() {
        for bytes in [
            &[0; 4][..],
            &[255; 4],
            &[2, 0, 0, 0, b'x'],
            &[1, 0, 0, 0, b'y'],
        ] {
            assert!(read_message::<Request>(bytes).is_err());
        }
    }
}
