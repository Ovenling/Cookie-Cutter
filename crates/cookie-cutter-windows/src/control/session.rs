//! Cancel private screenshots on lock, disconnect, suspend or logoff.
use super::{Event, SyncSender};
use std::{io, ptr, sync::OnceLock, thread};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
                WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory, WTSINFOEXW,
                WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

pub(super) fn require_unlocked() -> io::Result<()> {
    let mut data = ptr::null_mut();
    let mut bytes = 0;
    // SAFETY: WTS allocates the buffer. We check its length and level before
    // reading the level-one structure and free it once on every success path.
    let active = unsafe {
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut data,
            &mut bytes,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        if data.is_null() {
            return Err(io::Error::other("missing desktop session information"));
        }
        let unlocked = if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = ptr::read_unaligned(data.cast::<WTSINFOEXW>());
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionState == WTSActive
                && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
        } else {
            false
        };
        WTSFreeMemory(data.cast());
        unlocked
    };
    if active {
        Ok(())
    } else {
        Err(io::Error::other(
            "the desktop session is locked or disconnected",
        ))
    }
}

static EVENTS: OnceLock<SyncSender<Event>> = OnceLock::new();

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let event = match msg {
        WM_WTSSESSION_CHANGE
            if matches!(
                w as u32,
                WTS_SESSION_LOCK
                    | WTS_CONSOLE_DISCONNECT
                    | WTS_REMOTE_DISCONNECT
                    | WTS_SESSION_LOGOFF
            ) =>
        {
            Event::Cancel
        }
        WM_POWERBROADCAST if w as u32 == PBT_APMSUSPEND => Event::Cancel,
        WM_ENDSESSION if w != 0 => Event::Stop,
        WM_CLOSE => Event::Stop,
        // SAFETY: pass all other window messages to their default handler.
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    };
    if let Some(events) = EVENTS.get() {
        let _ = events.send(event);
    }
    1
}

pub(super) fn watch(tx: SyncSender<Event>) -> io::Result<()> {
    let (started, ready) = std::sync::mpsc::channel();
    EVENTS
        .set(tx.clone())
        .map_err(|_| io::Error::other("duplicate session watcher"))?;
    thread::Builder::new()
        .name("cc-session".into())
        .spawn(move || {
            // SAFETY: the hidden top-level window and its message pump are owned
            // by this thread. Class strings and window procedure have static lifetimes.
            unsafe {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    hInstance: GetModuleHandleW(ptr::null()),
                    lpszClassName: w!("Ovenling.CookieCutter.Session"),
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0 {
                    let _ = started.send(Err(io::Error::last_os_error()));
                    return;
                }
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class.lpszClassName,
                    ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    class.hInstance,
                    ptr::null(),
                );
                if hwnd.is_null()
                    || WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0
                {
                    let _ = started.send(Err(io::Error::last_os_error()));
                    return;
                }
                let _ = started.send(Ok(()));
                let mut message = MSG::default();
                while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&message);
                }
                WTSUnRegisterSessionNotification(hwnd);
                DestroyWindow(hwnd);
            }
            let _ = tx.send(Event::Stop);
        })?;
    ready
        .recv()
        .map_err(|_| io::Error::other("session watcher failed"))?
}
