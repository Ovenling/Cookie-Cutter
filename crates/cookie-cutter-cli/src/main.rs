use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cookie_cutter_core::Config;
use cookie_cutter_ipc::{
    ApiError, ApiErrorCode, BlockingClient, CaptureBeginParams, CaptureCancelParams,
    CaptureTerminalEvent, ConfigReloadParams, DEFAULT_CONTROL_TIMEOUT, DaemonStatusParams,
    ImageOpenParams, NotificationOverrides, Request, RequestBody, ResponseResult, RuntimePaths,
};

const EXIT_USAGE: u8 = 2;
const EXIT_UNAVAILABLE: u8 = 3;
const EXIT_BUSY: u8 = 4;
const EXIT_CAPABILITY: u8 = 5;
const EXIT_FAILED: u8 = 6;
const EXIT_PROTOCOL: u8 = 7;
const MAX_OFFLINE_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_STDIN_IMAGE_BYTES: u64 = 1024 * 1024 * 1024;
// Include the portal's human permission wait as well as maximum capture/setup.
const CAPTURE_START_TIMEOUT: Duration = Duration::from_secs(165);
const CONFIG_RELOAD_TIMEOUT: Duration = Duration::from_secs(6);

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("cookie-cutter: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

fn run(args: impl IntoIterator<Item = OsString>) -> Result<(), CliFailure> {
    let command = parse_args(args)?;
    match command {
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Version => {
            println!("Cookie Cutter {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::ImportStdin { notifications } => {
            if io::stdin().is_terminal() {
                return Err(CliFailure::usage(
                    "image data is required on stdin; pipe an image to cookie-cutter or use --file PATH",
                ));
            }
            let staged = StagedInput::from_stdin()?;
            invoke_daemon(&Command::ImportFile {
                file: staged.path.clone(),
                notifications,
            })
        }
        Command::ImportFile {
            file,
            notifications,
        } => {
            let file = canonical_image_path(&file)?;
            invoke_daemon(&Command::ImportFile {
                file,
                notifications,
            })
        }
        Command::ConfigCheck { file, print } => check_config(&file, print),
        command => invoke_daemon(&command),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Capture {
        wait: bool,
        notifications: NotificationOverrides,
    },
    ImportStdin {
        notifications: NotificationOverrides,
    },
    ImportFile {
        file: PathBuf,
        notifications: NotificationOverrides,
    },
    Cancel,
    Status {
        json: bool,
        verbose: bool,
    },
    Reload,
    ConfigCheck {
        file: PathBuf,
        print: bool,
    },
    Help,
    Version,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Command, CliFailure> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        return Ok(Command::ImportStdin {
            notifications: NotificationOverrides::default(),
        });
    };
    let command = command
        .to_str()
        .ok_or_else(|| CliFailure::usage("command is not valid UTF-8"))?;

    match command {
        option if option.starts_with("--") && !matches!(option, "--help" | "--version") => {
            parse_import_options(std::iter::once(OsString::from(option)).chain(args))
        }
        "capture" => {
            let mut wait = false;
            let mut notifications = NotificationOverrides::default();
            while let Some(argument) = args.next() {
                let Some(argument) = argument.to_str() else {
                    return Err(CliFailure::usage("capture option is not valid UTF-8"));
                };
                if argument == "--wait" && !wait {
                    wait = true;
                } else if !parse_notification_option(argument, &mut args, &mut notifications)? {
                    return Err(CliFailure::usage(format!(
                        "unknown or duplicate capture option {argument}"
                    )));
                }
            }
            Ok(Command::Capture {
                wait,
                notifications,
            })
        }
        "cancel" => no_extra(args, Command::Cancel),
        "reload" => no_extra(args, Command::Reload),
        "status" => {
            let mut json = false;
            let mut verbose = false;
            for argument in args {
                match argument.to_str() {
                    Some("--json") if !json => json = true,
                    Some("--verbose") if !verbose => verbose = true,
                    Some(other) => {
                        return Err(CliFailure::usage(format!("unknown status option {other}")));
                    }
                    None => return Err(CliFailure::usage("status option is not valid UTF-8")),
                }
            }
            Ok(Command::Status { json, verbose })
        }
        "config" => {
            let subcommand = args
                .next()
                .ok_or_else(|| CliFailure::usage("config requires the check subcommand"))?;
            if subcommand != "check" {
                return Err(CliFailure::usage("the only config subcommand is check"));
            }
            let flag = args
                .next()
                .ok_or_else(|| CliFailure::usage("config check requires --file PATH"))?;
            if flag != "--file" {
                return Err(CliFailure::usage("config check requires --file PATH"));
            }
            let file = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| CliFailure::usage("config check requires a path after --file"))?;
            let mut print = false;
            for argument in args {
                match argument.to_str() {
                    Some("--print") if !print => print = true,
                    Some(other) => {
                        return Err(CliFailure::usage(format!(
                            "unknown config check option {other}"
                        )));
                    }
                    None => {
                        return Err(CliFailure::usage("config check option is not valid UTF-8"));
                    }
                }
            }
            Ok(Command::ConfigCheck { file, print })
        }
        "help" | "--help" | "-h" => no_extra(args, Command::Help),
        "--version" | "-V" => no_extra(args, Command::Version),
        other => Err(CliFailure::usage(format!("unknown command {other}"))),
    }
}

fn parse_import_options(mut args: impl Iterator<Item = OsString>) -> Result<Command, CliFailure> {
    let mut notifications = NotificationOverrides::default();
    let mut file = None;
    while let Some(argument) = args.next() {
        let argument = argument
            .to_str()
            .ok_or_else(|| CliFailure::usage("image option is not valid UTF-8"))?;
        if argument == "--file" && file.is_none() {
            file = Some(PathBuf::from(args.next().ok_or_else(|| {
                CliFailure::usage("--file requires an image path")
            })?));
        } else if !parse_notification_option(argument, &mut args, &mut notifications)? {
            return Err(CliFailure::usage(format!(
                "unknown or duplicate image option {argument}"
            )));
        }
    }
    Ok(match file {
        Some(file) => Command::ImportFile {
            file,
            notifications,
        },
        None => Command::ImportStdin { notifications },
    })
}

fn parse_notification_option(
    argument: &str,
    args: &mut impl Iterator<Item = OsString>,
    notifications: &mut NotificationOverrides,
) -> Result<bool, CliFailure> {
    match argument {
        "--notifications" if notifications.enabled.is_none() => {
            notifications.enabled = Some(true);
        }
        "--no-notifications" if notifications.enabled.is_none() => {
            notifications.enabled = Some(false);
        }
        "--notification-timeout-ms" if notifications.timeout_ms.is_none() => {
            let value = next_option_value(args, argument)?;
            notifications.timeout_ms = Some(value.parse().map_err(|_| {
                CliFailure::usage("--notification-timeout-ms requires an unsigned integer")
            })?);
        }
        "--copy-notifications" if notifications.copy.enabled.is_none() => {
            notifications.copy.enabled = Some(true);
        }
        "--no-copy-notifications" if notifications.copy.enabled.is_none() => {
            notifications.copy.enabled = Some(false);
        }
        "--copy-notification-title" if notifications.copy.title.is_none() => {
            notifications.copy.title = Some(next_option_value(args, argument)?);
        }
        "--copy-notification-body" if notifications.copy.body.is_none() => {
            notifications.copy.body = Some(next_option_value(args, argument)?);
        }
        "--copy-notification-timeout-ms" if notifications.copy.timeout_ms.is_none() => {
            let value = next_option_value(args, argument)?;
            notifications.copy.timeout_ms = Some(value.parse().map_err(|_| {
                CliFailure::usage("--copy-notification-timeout-ms requires an unsigned integer")
            })?);
        }
        "--save-notifications" if notifications.save.enabled.is_none() => {
            notifications.save.enabled = Some(true);
        }
        "--no-save-notifications" if notifications.save.enabled.is_none() => {
            notifications.save.enabled = Some(false);
        }
        "--save-notification-title" if notifications.save.title.is_none() => {
            notifications.save.title = Some(next_option_value(args, argument)?);
        }
        "--save-notification-body" if notifications.save.body.is_none() => {
            notifications.save.body = Some(next_option_value(args, argument)?);
        }
        "--save-notification-timeout-ms" if notifications.save.timeout_ms.is_none() => {
            let value = next_option_value(args, argument)?;
            notifications.save.timeout_ms = Some(value.parse().map_err(|_| {
                CliFailure::usage("--save-notification-timeout-ms requires an unsigned integer")
            })?);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn next_option_value(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<String, CliFailure> {
    args.next()
        .ok_or_else(|| CliFailure::usage(format!("{option} requires a value")))?
        .into_string()
        .map_err(|_| CliFailure::usage(format!("{option} value is not valid UTF-8")))
}

fn no_extra(
    mut args: impl Iterator<Item = OsString>,
    command: Command,
) -> Result<Command, CliFailure> {
    if let Some(extra) = args.next() {
        return Err(CliFailure::usage(format!(
            "unexpected argument {}",
            extra.to_string_lossy()
        )));
    }
    Ok(command)
}

fn check_config(file: &PathBuf, print: bool) -> Result<(), CliFailure> {
    let metadata = fs::metadata(file).map_err(|error| {
        CliFailure::failed(format!("cannot inspect {}: {error}", file.display()))
    })?;
    if metadata.len() > MAX_OFFLINE_CONFIG_BYTES {
        return Err(CliFailure::failed(format!(
            "{} is too large ({} bytes; limit is {MAX_OFFLINE_CONFIG_BYTES})",
            file.display(),
            metadata.len()
        )));
    }
    let source = fs::read_to_string(file)
        .map_err(|error| CliFailure::failed(format!("cannot read {}: {error}", file.display())))?;
    let config = Config::from_toml(&source)
        .map_err(|error| CliFailure::failed(format!("invalid configuration: {error}")))?;
    if print {
        print!(
            "{}",
            config
                .to_toml()
                .map_err(|error| CliFailure::failed(format!(
                    "cannot serialize configuration: {error}"
                )))?
        );
    } else {
        println!("valid configuration (schema {})", config.schema_version);
    }
    Ok(())
}

fn canonical_image_path(file: &PathBuf) -> Result<PathBuf, CliFailure> {
    let canonical = fs::canonicalize(file)
        .map_err(|error| CliFailure::failed(format!("cannot open {}: {error}", file.display())))?;
    let metadata = fs::metadata(&canonical).map_err(|error| {
        CliFailure::failed(format!("cannot inspect {}: {error}", canonical.display()))
    })?;
    if !metadata.is_file() {
        return Err(CliFailure::failed(format!(
            "{} is not a regular file",
            canonical.display()
        )));
    }
    Ok(canonical)
}

#[derive(Debug)]
struct StagedInput {
    path: PathBuf,
}

impl StagedInput {
    fn from_stdin() -> Result<Self, CliFailure> {
        let paths = RuntimePaths::discover().map_err(|error| {
            CliFailure::unavailable(format!("daemon runtime is unavailable: {error}"))
        })?;
        paths.ensure_socket_dir().map_err(|error| {
            CliFailure::unavailable(format!("daemon runtime is unavailable: {error}"))
        })?;
        let path = paths
            .socket_dir()
            .join(format!("import-{}.image", uuid::Uuid::new_v4()));
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| {
                CliFailure::failed(format!("cannot stage piped image input: {error}"))
            })?;
        let staged = Self { path };
        copy_bounded_stdin(&mut output)?;
        output.flush().map_err(|error| {
            CliFailure::failed(format!("cannot finish staging piped image input: {error}"))
        })?;
        Ok(staged)
    }
}

impl Drop for StagedInput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn copy_bounded_stdin(output: &mut File) -> Result<(), CliFailure> {
    let mut input = io::stdin().lock();
    copy_bounded_image(&mut input, output, MAX_STDIN_IMAGE_BYTES)
}

fn copy_bounded_image(
    input: &mut impl Read,
    output: &mut impl Write,
    maximum_bytes: u64,
) -> Result<(), CliFailure> {
    let mut buffer = [0_u8; 16 * 1024];
    let mut total = 0_u64;
    loop {
        let count = input.read(&mut buffer).map_err(|error| {
            CliFailure::failed(format!("cannot read piped image input: {error}"))
        })?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(count).unwrap_or(u64::MAX))
            .ok_or_else(|| CliFailure::failed("piped image input is too large"))?;
        if total > maximum_bytes {
            return Err(CliFailure::failed(format!(
                "piped image input exceeds the {maximum_bytes} byte limit"
            )));
        }
        output.write_all(&buffer[..count]).map_err(|error| {
            CliFailure::failed(format!("cannot stage piped image input: {error}"))
        })?;
    }
    if total == 0 {
        return Err(CliFailure::failed("piped image input is empty"));
    }
    Ok(())
}

fn invoke_daemon(command: &Command) -> Result<(), CliFailure> {
    let paths = RuntimePaths::discover().map_err(|error| {
        CliFailure::unavailable(format!("daemon runtime is unavailable: {error}"))
    })?;
    let connection_timeout = match command {
        Command::Capture { .. } | Command::ImportFile { .. } | Command::Cancel => {
            CAPTURE_START_TIMEOUT
        }
        Command::Reload => CONFIG_RELOAD_TIMEOUT,
        Command::Status { .. }
        | Command::ConfigCheck { .. }
        | Command::ImportStdin { .. }
        | Command::Help
        | Command::Version => DEFAULT_CONTROL_TIMEOUT,
    };
    let mut client = BlockingClient::connect_runtime(&paths, connection_timeout)
        .map_err(|error| CliFailure::unavailable(format!("daemon is unavailable: {error}")))?;
    if matches!(command, Command::Capture { wait: true, .. }) {
        client.set_read_timeout(None).map_err(|error| {
            CliFailure::unavailable(format!("cannot wait for capture: {error}"))
        })?;
    }

    let request = match command {
        Command::Capture {
            wait,
            notifications,
        } => Request::new(RequestBody::CaptureBegin(CaptureBeginParams {
            wait: *wait,
            notifications: notifications.clone(),
        })),
        Command::ImportFile {
            file,
            notifications,
        } => Request::new(RequestBody::ImageOpen(ImageOpenParams {
            path: file.clone(),
            notifications: notifications.clone(),
        })),
        Command::Cancel => Request::new(RequestBody::CaptureCancel(CaptureCancelParams {
            session_id: None,
        })),
        Command::Status { .. } => Request::new(RequestBody::DaemonStatus(DaemonStatusParams {})),
        Command::Reload => Request::new(RequestBody::ConfigReload(ConfigReloadParams {})),
        Command::ConfigCheck { .. }
        | Command::ImportStdin { .. }
        | Command::Help
        | Command::Version => {
            unreachable!()
        }
    };

    let result = client
        .request(&request)
        .map_err(|error| CliFailure::unavailable(format!("control request failed: {error}")))?
        .into_result()
        .map_err(|error| CliFailure::api(&error))?;

    display_result(command, result)
}

fn display_result(command: &Command, result: ResponseResult) -> Result<(), CliFailure> {
    match (command, result) {
        (Command::Capture { .. }, ResponseResult::CaptureBegin(result)) => {
            println!("capture {} reached {:?}", result.session_id, result.state);
            if let Some(terminal) = result.terminal {
                println!("{}", terminal_message(&terminal));
            }
        }
        (Command::ImportFile { .. }, ResponseResult::CaptureBegin(result)) => {
            println!("image {} reached {:?}", result.session_id, result.state);
            if let Some(terminal) = result.terminal {
                println!("{}", terminal_message(&terminal));
            }
        }
        (Command::Cancel, ResponseResult::CaptureCancel(result)) => {
            if result.cancelled {
                println!("capture cancelled");
            } else {
                println!("no active capture");
            }
        }
        (Command::Reload, ResponseResult::ConfigReload(result)) => {
            println!(
                "configuration generation {} loaded",
                result.config_generation
            );
        }
        (Command::Status { json: true, .. }, ResponseResult::Status(mut result)) => {
            if let Some(error) = result.last_error.as_mut() {
                sanitize_api_error(error);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&result)
                    .map_err(|error| CliFailure::protocol(error.to_string()))?
            );
        }
        (Command::Status { verbose, .. }, ResponseResult::Status(result)) => {
            println!("Cookie Cutter {}", result.daemon_version);
            println!("state: {:?}", result.state);
            println!("capture backend: {:?}", result.backend.selected);
            let service = &result.clipboard_service;
            println!(
                "clipboard service: {}",
                if service.usable {
                    "ready"
                } else {
                    "unavailable"
                }
            );
            if let Some(session) = result.active_session_id {
                println!("active session: {session}");
            }
            let missing = result
                .capabilities
                .iter()
                .filter(|capability| capability.mandatory && !capability.available)
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                println!("missing mandatory capabilities:");
                for capability in missing {
                    println!("  - {:?}", capability.name);
                }
            }
            if *verbose {
                if let Some(diagnostic) = &service.diagnostic {
                    println!("clipboard diagnostic: {diagnostic}");
                }
                println!("global capture shortcuts: {}", result.capture_hotkeys);
                if let Some(reason) = &result.hotkey_error {
                    println!("shortcut diagnostic: {reason}");
                }
                let memory = &result.image_memory;
                println!(
                    "image memory: {} bytes in use, {} bytes high-water, {} bytes limit",
                    memory.in_use_bytes, memory.high_water_bytes, memory.limit_bytes
                );
                println!("capabilities:");
                for capability in result.capabilities {
                    println!(
                        "  {:?}: {}{}",
                        capability.name,
                        if capability.available {
                            "available"
                        } else {
                            "missing"
                        },
                        capability
                            .advertised_version
                            .map_or_else(String::new, |version| format!(" (v{version})"))
                    );
                }
            }
            if let Some(error) = result.last_error {
                println!("last error: {}", SafeApiDiagnostic::from(&error));
            }
        }
        _ => {
            return Err(CliFailure::protocol(
                "daemon returned a result for a different method",
            ));
        }
    }
    Ok(())
}

fn terminal_message(terminal: &CaptureTerminalEvent) -> String {
    match terminal {
        CaptureTerminalEvent::Copied => "capture copied".to_owned(),
        CaptureTerminalEvent::Saved => "capture saved".to_owned(),
        CaptureTerminalEvent::SentToPantry => "capture sent to Pantry".to_owned(),
        CaptureTerminalEvent::Pinned { pin_id } => format!("capture pinned as {pin_id}"),
        CaptureTerminalEvent::Cancelled => "capture cancelled".to_owned(),
        CaptureTerminalEvent::Failed { error } => {
            format!("capture failed: {}", SafeApiDiagnostic::from(error))
        }
    }
}

fn sanitize_api_error(error: &mut ApiError) {
    safe_api_message(error.code).clone_into(&mut error.message);
    error.details.clear();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SafeApiDiagnostic {
    code: ApiErrorCode,
}

impl From<&ApiError> for SafeApiDiagnostic {
    fn from(error: &ApiError) -> Self {
        Self { code: error.code }
    }
}

impl fmt::Display for SafeApiDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{:?}: {}",
            self.code,
            safe_api_message(self.code)
        )
    }
}

const fn safe_api_message(code: ApiErrorCode) -> &'static str {
    match code {
        ApiErrorCode::CaptureBusy => "a screen capture is already active",
        ApiErrorCode::ProtocolUnavailable => "a required screen-capture capability is unavailable",
        ApiErrorCode::CaptureFailed => "the screen capture failed",
        ApiErrorCode::CaptureTimeout => "the screen capture timed out",
        ApiErrorCode::OutputTopologyChanged => "the display layout changed",
        ApiErrorCode::OverlayFailed => "the editor overlay failed",
        ApiErrorCode::ClipboardUnavailable => "the clipboard is unavailable",
        ApiErrorCode::PantryUnavailable => "the image could not be sent to Pantry",
        ApiErrorCode::SavePermissionDenied => "the save destination is not writable",
        ApiErrorCode::SaveNoSpace => "the save destination has no available space",
        ApiErrorCode::RenderFailed => "the screenshot could not be rendered",
        ApiErrorCode::StrongEffectRenderFailed => "strong-effect rendering failed",
        ApiErrorCode::ResourceLimit => "the operation exceeds a resource limit",
        ApiErrorCode::InvalidConfig => "the Cookie Cutter configuration is invalid",
        ApiErrorCode::RendererLost => "the renderer became unavailable",
        ApiErrorCode::WaylandDisconnected => "the Wayland connection was lost",
        ApiErrorCode::InternalInvariant => {
            "Cookie Cutter encountered an internal consistency error"
        }
        ApiErrorCode::MalformedMessage => "the control message was malformed",
        ApiErrorCode::MessageTooLarge => "the control message exceeded its size limit",
        ApiErrorCode::TruncatedMessage => "the control message ended unexpectedly",
        ApiErrorCode::RequestTimeout => "the control request timed out",
        ApiErrorCode::UnsupportedProtocol => "the control protocol version is unsupported",
        ApiErrorCode::UnknownMethod => "the control method is unknown",
        ApiErrorCode::InvalidRequest => "the control request is invalid",
        ApiErrorCode::ServerBusy => "the daemon is busy",
        ApiErrorCode::Unauthorized => "the control request was not authorized",
    }
}

fn print_help() {
    println!(
        "Cookie Cutter control client\n\n\
Usage:\n  cookie-cutter capture [--wait] [NOTIFICATION OPTIONS]\n  cookie-cutter cancel\n  cookie-cutter status [--json] [--verbose]\n  cookie-cutter reload\n  cookie-cutter config check --file PATH\n\n\
  grim | cookie-cutter [NOTIFICATION OPTIONS]\n  cookie-cutter --file PATH [NOTIFICATION OPTIONS]\n\n\
Use rolling-pin IMAGE or pipe an image to rolling-pin for direct pinning.\n\n\
Notification options:\n  --notifications | --no-notifications\n  --notification-timeout-ms MILLISECONDS\n  --copy-notifications | --no-copy-notifications\n  --copy-notification-title FORMAT\n  --copy-notification-body FORMAT\n  --copy-notification-timeout-ms MILLISECONDS\n  --save-notifications | --no-save-notifications\n  --save-notification-title FORMAT\n  --save-notification-body FORMAT\n  --save-notification-timeout-ms MILLISECONDS\n\n\
The daemon must already be running in the graphical user session."
    );
}

#[derive(Debug)]
struct CliFailure {
    code: u8,
    message: String,
}

impl CliFailure {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_USAGE,
            message: message.into(),
        }
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_UNAVAILABLE,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_FAILED,
            message: message.into(),
        }
    }

    fn protocol(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_PROTOCOL,
            message: message.into(),
        }
    }

    fn api(error: &ApiError) -> Self {
        let code = match error.code {
            ApiErrorCode::CaptureBusy => EXIT_BUSY,
            ApiErrorCode::ProtocolUnavailable => EXIT_CAPABILITY,
            ApiErrorCode::UnsupportedProtocol => EXIT_PROTOCOL,
            _ => EXIT_FAILED,
        };
        Self {
            code,
            message: SafeApiDiagnostic::from(error).to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use cookie_cutter_ipc::NotificationActionOverrides;

    fn args<'a>(values: &'a [&'a str]) -> impl Iterator<Item = OsString> + 'a {
        values.iter().map(OsString::from)
    }

    #[test]
    fn removed_direct_pin_options_are_unknown() {
        for options in [
            vec!["--pin"],
            vec!["--file", "/tmp/image.png", "--pin"],
            vec!["--pin", "--file", "/tmp/image.png"],
            vec!["capture", "--pin"],
        ] {
            let failure = parse_args(args(&options)).unwrap_err();
            assert_eq!(failure.code, EXIT_USAGE);
            assert!(failure.message.starts_with("unknown "));
        }
    }

    #[test]
    fn removed_pin_controls_are_unknown() {
        for options in [vec!["pins"], vec!["pins", "interactive"]] {
            let failure = parse_args(args(&options)).unwrap_err();
            assert_eq!(failure.code, EXIT_USAGE);
            assert!(failure.message.starts_with("unknown "));
        }
    }

    #[test]
    fn parses_every_public_command() {
        assert_eq!(
            parse_args(args(&[])).unwrap(),
            Command::ImportStdin {
                notifications: NotificationOverrides::default(),
            }
        );
        assert_eq!(
            parse_args(args(&["--file", "/tmp/source.png"])).unwrap(),
            Command::ImportFile {
                file: PathBuf::from("/tmp/source.png"),
                notifications: NotificationOverrides::default(),
            }
        );
        assert_eq!(
            parse_args(args(&["capture"])).unwrap(),
            Command::Capture {
                wait: false,
                notifications: NotificationOverrides::default(),
            }
        );
        assert_eq!(
            parse_args(args(&["capture", "--wait"])).unwrap(),
            Command::Capture {
                wait: true,
                notifications: NotificationOverrides::default(),
            }
        );
        assert_eq!(parse_args(args(&["cancel"])).unwrap(), Command::Cancel);
        assert_eq!(parse_args(args(&["reload"])).unwrap(), Command::Reload);
        assert_eq!(
            parse_args(args(&["status", "--verbose", "--json"])).unwrap(),
            Command::Status {
                json: true,
                verbose: true
            }
        );
        assert_eq!(
            parse_args(args(&["config", "check", "--file", "config.toml"])).unwrap(),
            Command::ConfigCheck {
                file: PathBuf::from("config.toml"),
                print: false,
            }
        );
        assert_eq!(
            parse_args(args(&[
                "config",
                "check",
                "--file",
                "config.toml",
                "--print"
            ]))
            .unwrap(),
            Command::ConfigCheck {
                file: PathBuf::from("config.toml"),
                print: true,
            }
        );
    }

    #[test]
    fn parses_notification_overrides_for_capture_file_and_stdin_imports() {
        let expected = NotificationOverrides {
            enabled: Some(false),
            timeout_ms: Some(8_000),
            copy: NotificationActionOverrides {
                enabled: Some(true),
                title: Some(String::new()),
                body: Some("Copied: {message}".to_owned()),
                timeout_ms: Some(1_000),
            },
            save: NotificationActionOverrides {
                enabled: Some(false),
                title: Some("Saved: {action}".to_owned()),
                body: Some(String::new()),
                timeout_ms: Some(2_000),
            },
        };
        let flags = [
            "--no-notifications",
            "--notification-timeout-ms",
            "8000",
            "--copy-notifications",
            "--copy-notification-title",
            "",
            "--copy-notification-body",
            "Copied: {message}",
            "--copy-notification-timeout-ms",
            "1000",
            "--no-save-notifications",
            "--save-notification-title",
            "Saved: {action}",
            "--save-notification-body",
            "",
            "--save-notification-timeout-ms",
            "2000",
        ];
        let mut capture = vec!["capture"];
        capture.extend(flags);
        assert_eq!(
            parse_args(args(&capture)).unwrap(),
            Command::Capture {
                wait: false,
                notifications: expected.clone(),
            }
        );
        let mut file = vec!["--file", "/tmp/source.png"];
        file.extend(flags);
        assert_eq!(
            parse_args(args(&file)).unwrap(),
            Command::ImportFile {
                file: PathBuf::from("/tmp/source.png"),
                notifications: expected.clone(),
            }
        );
        assert_eq!(
            parse_args(args(&flags)).unwrap(),
            Command::ImportStdin {
                notifications: expected,
            }
        );
    }

    #[test]
    fn piped_image_copy_rejects_empty_and_over_limit_input() {
        let mut output = Vec::new();
        copy_bounded_image(&mut Cursor::new(b"image"), &mut output, 5).unwrap();
        assert_eq!(output, b"image");

        let empty = copy_bounded_image(&mut Cursor::new([]), &mut Vec::new(), 5).unwrap_err();
        assert_eq!(empty.code, EXIT_FAILED);
        assert!(empty.message.contains("empty"));

        let oversized =
            copy_bounded_image(&mut Cursor::new(b"image!"), &mut Vec::new(), 5).unwrap_err();
        assert_eq!(oversized.code, EXIT_FAILED);
        assert!(oversized.message.contains("exceeds"));
    }

    #[test]
    fn rejects_unknown_or_duplicate_options() {
        assert!(parse_args(args(&["capture", "--json"])).is_err());
        assert!(parse_args(args(&["capture", "--wait", "--wait"])).is_err());
        assert!(parse_args(args(&["capture", "--notifications", "--no-notifications"])).is_err());
        assert!(parse_args(args(&["capture", "--copy-notification-title"])).is_err());
        assert!(parse_args(args(&["capture", "--notification-timeout-ms", "later"])).is_err());
        assert!(
            parse_args(args(&[
                "capture",
                "--copy-notifications",
                "--no-copy-notifications"
            ]))
            .is_err()
        );
        assert!(parse_args(args(&["status", "--json", "--json"])).is_err());
        assert!(parse_args(args(&["cancel", "extra"])).is_err());
        assert!(parse_args(args(&["pins"])).is_err());
        assert!(parse_args(args(&["pins", "interactive", "extra"])).is_err());
        assert!(parse_args(args(&["--file"])).is_err());
        assert!(parse_args(args(&["--file", "one.png", "--file", "two.png"])).is_err());
        assert!(parse_args(args(&["--file", "one.png", "two.png"])).is_err());
    }

    #[test]
    fn normal_api_output_uses_only_codes_and_fixed_content_safe_messages() {
        const SECRET: &str = "PRIVATE_ANNOTATION_OR_PIXEL_TEXT_918273";
        const FULL_PATH: &str = "/private/screenshots/PRIVATE_ANNOTATION_OR_PIXEL_TEXT_918273.png";
        let mut error = ApiError::new(
            ApiErrorCode::CaptureFailed,
            format!("{SECRET} at {FULL_PATH}"),
        );
        error
            .details
            .insert("private".to_owned(), FULL_PATH.to_owned());

        let diagnostic = SafeApiDiagnostic::from(&error).to_string();
        let failure = CliFailure::api(&error).message;
        let terminal = terminal_message(&CaptureTerminalEvent::Failed {
            error: error.clone(),
        });
        sanitize_api_error(&mut error);
        let json = serde_json::to_string(&error).unwrap();
        let formatted = [diagnostic, failure, terminal, json].join("\n");

        assert!(formatted.len() < 1_024);
        assert!(formatted.contains("CaptureFailed"));
        assert!(formatted.contains("the screen capture failed"));
        assert!(!formatted.contains(SECRET));
        assert!(!formatted.contains(FULL_PATH));
        assert!(!formatted.contains("\"details\""));
    }
}
