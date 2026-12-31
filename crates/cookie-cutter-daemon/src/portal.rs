//! Public Screenshot portal. All waiting stays on the cancellable capture worker.
use std::{
    collections::HashMap,
    future::Future,
    os::unix::ffi::OsStringExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use futures_lite::{StreamExt, future};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use crate::ToApiError;
use cookie_cutter_ipc::{ApiError, ApiErrorCode};

/// Permission dialogs need a human-scale deadline, separate from Wayland I/O.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(60);
const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const OBJECT: &str = "/org/freedesktop/portal/desktop";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PortalError {
    #[error(
        "the Screenshot portal is unavailable; install and start the desktop's xdg-desktop-portal backend"
    )]
    Unavailable,
    #[error("the desktop declined or cancelled the screenshot request")]
    Declined,
    #[error("the screenshot request was cancelled")]
    Cancelled,
    #[error("the screenshot permission request timed out")]
    Timeout,
    #[error("the desktop returned an invalid screenshot response")]
    InvalidResponse,
    #[error("the desktop could not capture the screenshot")]
    Failed,
}

impl ToApiError for PortalError {
    fn to_api_error(&self) -> ApiError {
        let code = match self {
            Self::Unavailable => ApiErrorCode::ProtocolUnavailable,
            Self::Timeout => ApiErrorCode::CaptureTimeout,
            Self::Cancelled | Self::Declined => ApiErrorCode::RequestTimeout,
            Self::Failed | Self::InvalidResponse => ApiErrorCode::CaptureFailed,
        };
        // Every message is static and contains no D-Bus payload or file path.
        ApiError::new(code, self.to_string())
    }
}

/// Requests a whole-desktop screenshot. The portal owns its returned file;
/// callers read it but must not remove arbitrary portal-provided paths.
///
/// # Errors
/// Returns a bounded, content-free error for unavailable portals, declined
/// permission, cancellation, timeout or invalid desktop responses.
pub fn screenshot(cancel: &AtomicBool) -> Result<PathBuf, PortalError> {
    async_io::block_on(async {
        let deadline = Instant::now() + PERMISSION_TIMEOUT;
        let connection = interruptible(
            async {
                Connection::session()
                    .await
                    .map_err(|_| PortalError::Unavailable)
            },
            cancel,
            deadline,
        )
        .await?;
        request(&connection, cancel, deadline).await
    })
}

async fn interruptible<T>(
    operation: impl Future<Output = Result<T, PortalError>>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<T, PortalError> {
    if cancel.load(Ordering::Acquire) {
        return Err(PortalError::Cancelled);
    }
    future::race(operation, async {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(PortalError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(PortalError::Timeout);
            }
            async_io::Timer::after(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn close_request(connection: &Connection, path: &str) {
    // Even a broken portal must not prevent cancellation and capture-hold release.
    future::race(
        async {
            if let Ok(request) = Proxy::new(
                connection,
                DESTINATION,
                path,
                "org.freedesktop.portal.Request",
            )
            .await
            {
                let _: Result<(), _> = request.call("Close", &()).await;
            }
        },
        async {
            async_io::Timer::after(Duration::from_millis(200)).await;
        },
    )
    .await;
}

async fn request(
    connection: &Connection,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<PathBuf, PortalError> {
    let token = format!("cookie_cutter_{}", uuid::Uuid::new_v4().simple());
    let sender = connection
        .unique_name()
        .ok_or(PortalError::Unavailable)?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("{OBJECT}/request/{sender}/{token}");
    let result = interruptible(
        async {
            let request = Proxy::new(
                connection,
                DESTINATION,
                path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .await
            .map_err(|_| PortalError::Unavailable)?;
            // A fast response may be emitted before Screenshot's method return.
            let mut responses = request
                .receive_signal("Response")
                .await
                .map_err(|_| PortalError::Unavailable)?;
            let portal = Proxy::new(
                connection,
                DESTINATION,
                OBJECT,
                "org.freedesktop.portal.Screenshot",
            )
            .await
            .map_err(|_| PortalError::Unavailable)?;
            let mut options = HashMap::from([
                ("handle_token", Value::from(token.as_str())),
                ("interactive", Value::from(false)),
                ("modal", Value::from(false)),
            ]);
            // Older portal implementations use non-interactive whole-screen capture.
            // Version 3 makes the whole-screen target explicit.
            let version: u32 = portal
                .get_property("version")
                .await
                .map_err(|_| PortalError::Unavailable)?;
            if version >= 3 {
                let targets: u32 = portal
                    .get_property("AvailableTargets")
                    .await
                    .map_err(|_| PortalError::Unavailable)?;
                if targets & 1 == 0 {
                    return Err(PortalError::Unavailable);
                }
                options.insert("target", Value::from(1_u32));
            }
            let handle: OwnedObjectPath = portal
                .call("Screenshot", &("", options))
                .await
                .map_err(|_| PortalError::Unavailable)?;
            if handle.as_str() != path {
                close_request(connection, handle.as_str()).await;
                return Err(PortalError::InvalidResponse);
            }
            let response = responses.next().await.ok_or(PortalError::Failed)?;
            let (code, values): (u32, HashMap<String, OwnedValue>) = response
                .body()
                .deserialize()
                .map_err(|_| PortalError::InvalidResponse)?;
            match code {
                0 => {
                    let uri = values
                        .get("uri")
                        .and_then(|value| <&str>::try_from(value).ok())
                        .ok_or(PortalError::InvalidResponse)?;
                    local_path(uri)
                }
                1 => Err(PortalError::Declined),
                _ => Err(PortalError::Failed),
            }
        },
        cancel,
        deadline,
    )
    .await;
    if result.is_err() {
        close_request(connection, &path).await;
    }
    result
}

fn local_path(uri: &str) -> Result<PathBuf, PortalError> {
    let path = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))
        .filter(|path| path.starts_with('/') && !path.contains(['?', '#']))
        .ok_or(PortalError::InvalidResponse)?;
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = bytes.next().and_then(|b| char::from(b).to_digit(16));
            let low = bytes.next().and_then(|b| char::from(b).to_digit(16));
            let (Some(high), Some(low)) = (high, low) else {
                return Err(PortalError::InvalidResponse);
            };
            u8::try_from(high * 16 + low).map_err(|_| PortalError::InvalidResponse)?
        } else {
            byte
        };
        if byte == 0 {
            return Err(PortalError::InvalidResponse);
        }
        decoded.push(byte);
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absolute_local_file_uris_are_accepted() {
        assert_eq!(
            local_path("file:///tmp/Screen%20shot.png").unwrap(),
            PathBuf::from("/tmp/Screen shot.png")
        );
        assert_eq!(
            local_path("file://localhost/tmp/%FF").unwrap(),
            PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/\xff".to_vec()))
        );
        for uri in [
            "https://example.org/image.png",
            "file://host/tmp/a",
            "file:relative",
            "file:///tmp/a?x",
            "file:///tmp/a#x",
            "file:///tmp/%",
            "file:///tmp/%GG",
            "file:///tmp/%00",
        ] {
            assert_eq!(local_path(uri), Err(PortalError::InvalidResponse), "{uri}");
        }
    }

    #[test]
    fn a_stalled_operation_is_cancellable_and_has_a_deadline() {
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            async_io::block_on(interruptible::<()>(
                future::pending(),
                &cancelled,
                Instant::now() + Duration::from_secs(60)
            )),
            Err(PortalError::Cancelled)
        );
        let running = AtomicBool::new(false);
        let start = Instant::now();
        assert_eq!(
            async_io::block_on(interruptible::<()>(
                future::pending(),
                &running,
                start + Duration::from_millis(20)
            )),
            Err(PortalError::Timeout)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

#[cfg(test)]
#[path = "portal/tests.rs"]
mod dbus_tests;
