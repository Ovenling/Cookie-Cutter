//! Console entry point for scripts, shell shortcuts and image pipes.
#[path = "../control.rs"]
mod control;

use control::{IMAGE_LIMIT, Request, Response};
use cookie_cutter_core::Config;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "\
Cookie Cutter for Windows
Usage:
  cookie-cutter capture [--wait]
  cookie-cutter --file PATH
  <encoded image bytes> | cookie-cutter
  cookie-cutter status [--json] [--verbose]
  cookie-cutter cancel
  cookie-cutter reload
  cookie-cutter quit
  cookie-cutter config check --file PATH [--print]
  cookie-cutter --version

Capture, import and enabling global shortcuts start the background process on demand.
Reload applies global shortcuts and starts the listener when needed.
Imported files and pipes are limited to 64 MiB.";

#[derive(Debug)]
enum Action {
    Help,
    Version,
    Validate { path: PathBuf, print: bool },
    Import(Option<PathBuf>),
    Status { json: bool, verbose: bool },
    Send(Request),
}

fn parse(args: &[OsString]) -> Result<Action, &'static str> {
    match args {
        [] => Ok(Action::Import(None)),
        [name] if name == "--version" || name == "-V" => Ok(Action::Version),
        [name] if name == "--help" || name == "-h" || name == "help" => Ok(Action::Help),
        [name, file] if name == "--file" => Ok(Action::Import(Some(file.into()))),
        [cmd, sub, option, file, rest @ ..]
            if cmd == "config"
                && sub == "check"
                && option == "--file"
                && (rest.is_empty() || matches!(rest, [option] if option == "--print")) =>
        {
            Ok(Action::Validate {
                path: file.into(),
                print: !rest.is_empty(),
            })
        }
        [name, flags @ ..] if name == "status" => {
            let (mut json, mut verbose) = (false, false);
            for flag in flags {
                if flag == "--json" && !json {
                    json = true;
                } else if flag == "--verbose" && !verbose {
                    verbose = true;
                } else {
                    return Err("unknown or repeated status option");
                }
            }
            Ok(Action::Status { json, verbose })
        }
        [name, options @ ..]
            if name == "capture"
                && (options.is_empty() || matches!(options, [option] if option == "--wait")) =>
        {
            Ok(Action::Send(Request::Capture {
                wait: !options.is_empty(),
            }))
        }
        [name] if name == "cancel" => Ok(Action::Send(Request::Cancel)),
        [name] if name == "quit" => Ok(Action::Send(Request::Quit)),
        [name] if name == "reload" => Ok(Action::Send(Request::Reload)),
        _ => Err("invalid arguments"),
    }
}

fn regular(path: &Path, limit: u64) -> io::Result<File> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(io::Error::other(format!(
            "expected a regular file of at most {limit} bytes"
        )));
    }
    Ok(file)
}

fn config_check(path: &Path, print: bool) -> io::Result<()> {
    const LIMIT: u64 = 1024 * 1024;
    let mut text = String::new();
    regular(path, LIMIT)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > LIMIT {
        return Err(io::Error::other("configuration exceeds 1 MiB"));
    }
    let config = Config::from_toml(&text).map_err(io::Error::other)?;
    if print {
        print!("{}", config.to_toml().map_err(io::Error::other)?);
    } else {
        println!("valid configuration (schema {})", config.schema_version);
    }
    Ok(())
}

fn image_bytes(reader: impl Read, limit: u32) -> io::Result<Vec<u8>> {
    let mut bytes = vec![];
    reader.take(u64::from(limit) + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > limit as usize {
        return Err(io::Error::other(format!(
            "expected 1 to {limit} encoded image bytes"
        )));
    }
    Ok(bytes)
}

fn run(action: Action) -> io::Result<ExitCode> {
    let response = match action {
        Action::Help => {
            println!("{HELP}");
            return Ok(ExitCode::SUCCESS);
        }
        Action::Version => {
            println!("Cookie Cutter {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        Action::Validate { path, print } => {
            config_check(&path, print)?;
            return Ok(ExitCode::SUCCESS);
        }
        Action::Import(path) => {
            // Open files with the client's credentials. No path is ever sent
            // to the resident, and piped input never needs a temporary file.
            let mut bytes = if let Some(path) = path {
                image_bytes(regular(&path, u64::from(IMAGE_LIMIT))?, IMAGE_LIMIT)?
            } else {
                if io::stdin().is_terminal() {
                    return Err(io::Error::other(
                        "use capture, --file PATH or pipe an image to stdin",
                    ));
                }
                image_bytes(io::stdin().lock(), IMAGE_LIMIT)?
            };
            let result = control::request(
                Request::Import {
                    size: bytes.len() as u32,
                },
                &bytes,
            );
            bytes.fill(0);
            result?
        }
        Action::Status { json, verbose } => {
            let Response::Status(status) = control::request(Request::Status, &[])? else {
                return Err(io::Error::other("unexpected daemon status response"));
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "Cookie Cutter {}\nstate: {}",
                    env!("CARGO_PKG_VERSION"),
                    status.state
                );
                if verbose {
                    println!("capture backend: {}", status.backend);
                    println!("active capture shortcuts: {}", status.capture_hotkeys);
                    if let Some(message) = status.hotkey_error {
                        println!("global shortcut error: {message}");
                    }
                    if let Some(pid) = status.pid {
                        println!("daemon PID: {pid}");
                    }
                    if let Some(pid) = status.editor_pid {
                        println!("editor PID: {pid}");
                    }
                }
            }
            return Ok(ExitCode::SUCCESS);
        }
        Action::Send(command) => control::request(command, &[])?,
    };
    match response {
        Response::Editing => println!("editing"),
        Response::Finished => println!("capture finished"),
        Response::Cancelled => println!("capture cancelled"),
        Response::Idle => println!("no active capture"),
        Response::Reloaded => {
            println!("shortcuts reloaded and configuration valid for the next capture")
        }
        Response::Stopped => println!("daemon stopped"),
        Response::Busy => {
            eprintln!("cookie-cutter: an editor is already active");
            return Ok(ExitCode::from(4));
        }
        Response::Failed(reason) => return Err(io::Error::other(reason)),
        Response::Status(_) | Response::SendImage => {
            return Err(io::Error::other("unexpected daemon response"));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let action = match parse(&args) {
        Ok(action) => action,
        Err(why) => {
            eprintln!("cookie-cutter: {why}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    run(action).unwrap_or_else(|error| {
        eprintln!("cookie-cutter: {error}");
        ExitCode::from(6)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args<const N: usize>(words: [&str; N]) -> Result<Action, &'static str> {
        parse(&words.map(OsString::from))
    }

    #[test]
    fn waits_only_when_requested_and_rejects_ambiguous_options() {
        assert!(matches!(
            args(["capture", "--wait"]),
            Ok(Action::Send(Request::Capture { wait: true }))
        ));
        assert!(matches!(
            args(["status", "--verbose", "--json"]),
            Ok(Action::Status {
                json: true,
                verbose: true
            })
        ));
        assert!(matches!(
            args(["--file", "picture one.png"]),
            Ok(Action::Import(Some(_)))
        ));
        assert!(matches!(args([]), Ok(Action::Import(None))));
        assert!(args(["capture", "--wait", "--wait"]).is_err());
        assert!(args(["status", "--json", "--json"]).is_err());
        assert!(args(["--file"]).is_err());
        assert!(args(["quit", "--force"]).is_err());
    }

    #[test]
    fn reads_only_nonempty_bounded_image_input() {
        assert_eq!(image_bytes(&[1, 2, 3][..], 3).unwrap(), [1, 2, 3]);
        assert!(image_bytes(&[][..], 3).is_err());
        assert!(image_bytes(&[1, 2, 3][..], 2).is_err());
    }
}
