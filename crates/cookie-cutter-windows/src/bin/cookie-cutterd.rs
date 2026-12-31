#![windows_subsystem = "windows"]

#[path = "../control.rs"]
mod control;
#[path = "../control/server.rs"]
mod server;

use control::{Request, Response};
use std::{env, io, process::ExitCode, ptr};
use windows_sys::{
    Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
    core::w,
};

fn run(args: &[String]) -> io::Result<()> {
    let response = match args {
        [] => control::request(Request::Capture { wait: false }, &[])?,
        [arg] if arg == "--background" => return server::serve(),
        [arg] if arg == "--quit-if-idle" => control::request(Request::QuitIfIdle, &[])?,
        [arg] if arg == "--quit" => control::request(Request::Quit, &[])?,
        [arg] if arg == "--version" => {
            println!("Cookie Cutter {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {
            return Err(io::Error::other(
                "expected --background, --quit, --quit-if-idle or no arguments",
            ));
        }
    };
    match response {
        // Double-clicking the shortcut should not overlay an existing capture
        // with a message box.
        Response::Busy if !args.is_empty() => Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            "Cookie Cutter is editing an image",
        )),
        Response::Editing | Response::Stopped | Response::Busy | Response::Cancelled => Ok(()),
        Response::Failed(why) => Err(io::Error::other(why)),
        _ => Err(io::Error::other("unexpected response from Cookie Cutter")),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.kind() == io::ErrorKind::ResourceBusy => ExitCode::from(4),
        Err(error) => {
            if args.is_empty() {
                let reason: Vec<_> = error.to_string().encode_utf16().chain(Some(0)).collect();
                // SAFETY: both strings are NUL-terminated for the entire modal call.
                unsafe {
                    MessageBoxW(
                        ptr::null_mut(),
                        reason.as_ptr(),
                        w!("Cookie Cutter"),
                        MB_ICONERROR | MB_OK,
                    );
                }
            } else {
                eprintln!("cookie-cutterd: {error}");
            }
            ExitCode::FAILURE
        }
    }
}
