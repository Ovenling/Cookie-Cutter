use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;
use uuid::Uuid;

use crate::auth::{AuthError, PeerCredentials, authenticate_same_uid};
use crate::framing::{FrameError, read_frame, write_frame};
use crate::protocol::{ProtocolValidationError, Request, Response};
use crate::runtime::{RuntimePathError, RuntimePaths};

/// Default deadline for ordinary one-request control connections.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(2);

/// A blocking, one-request-at-a-time `Cookie Cutter` control client.
#[derive(Debug)]
pub struct BlockingClient {
    stream: UnixStream,
    peer: PeerCredentials,
}

impl BlockingClient {
    /// Connects to an explicit Unix-domain socket and authenticates its owner.
    ///
    /// # Errors
    ///
    /// Returns an error when connection, deadline configuration, or same-UID
    /// peer authentication fails.
    pub fn connect(path: impl AsRef<Path>, timeout: Duration) -> Result<Self, ClientError> {
        let path = path.as_ref();
        let stream = UnixStream::connect(path).map_err(|source| ClientError::Connect {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_stream(stream, timeout)
    }

    /// Validates and connects to the canonical runtime control socket.
    ///
    /// # Errors
    ///
    /// Returns an error when runtime-path validation or any connection step
    /// fails.
    pub fn connect_runtime(paths: &RuntimePaths, timeout: Duration) -> Result<Self, ClientError> {
        paths.validate_control_socket()?;
        Self::connect(paths.control_socket(), timeout)
    }

    /// Wraps an already-connected stream, installs deadlines, and authenticates
    /// the peer before any application bytes are exchanged.
    ///
    /// # Errors
    ///
    /// Returns an error for a zero timeout, failed deadline configuration, or
    /// peer credential mismatch/query failure.
    pub fn from_stream(stream: UnixStream, timeout: Duration) -> Result<Self, ClientError> {
        if timeout.is_zero() {
            return Err(ClientError::InvalidTimeout);
        }
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|source| ClientError::ConfigureTimeout { source })?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|source| ClientError::ConfigureTimeout { source })?;
        let peer = authenticate_same_uid(&stream)?;
        Ok(Self { stream, peer })
    }

    /// Returns the credentials authenticated when the connection was created.
    #[must_use]
    pub const fn peer_credentials(&self) -> PeerCredentials {
        self.peer
    }

    /// Changes only the response-read deadline after the authenticated
    /// connection has been established. `None` is intended for the explicit
    /// `capture --wait` terminal-event stream; request writes remain bounded.
    ///
    /// # Errors
    ///
    /// Returns an error if the operating system rejects the deadline.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), ClientError> {
        self.stream
            .set_read_timeout(timeout)
            .map_err(|source| ClientError::ConfigureTimeout { source })
    }

    /// Sends one request and receives its correlated response.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid protocol values, frame I/O/JSON failures,
    /// or a response carrying a different request ID.
    pub fn request(&mut self, request: &Request) -> Result<Response, ClientError> {
        request.validate().map_err(ClientError::InvalidRequest)?;
        write_frame(&mut self.stream, request)?;
        let response: Response = read_frame(&mut self.stream)?;
        response.validate().map_err(ClientError::InvalidResponse)?;
        if response.request_id != request.request_id {
            return Err(ClientError::RequestIdMismatch {
                expected: request.request_id,
                actual: response.request_id,
            });
        }
        Ok(response)
    }
}

/// Connects, authenticates, sends one request, and reads one response.
///
/// # Errors
///
/// Returns any connection, authentication, framing, validation, or response
/// correlation error encountered by [`BlockingClient`].
pub fn send_request(
    path: impl AsRef<Path>,
    request: &Request,
    timeout: Duration,
) -> Result<Response, ClientError> {
    BlockingClient::connect(path, timeout)?.request(request)
}

/// A blocking-client setup, transport, or correlation failure.
#[derive(Debug, Error)]
pub enum ClientError {
    #[error("control timeout must be greater than zero")]
    InvalidTimeout,
    #[error("could not connect to control socket at {path}", path = .path.display())]
    Connect {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("could not configure control-socket deadline")]
    ConfigureTimeout {
        #[source]
        source: io::Error,
    },
    #[error("control-socket peer authentication failed")]
    Authentication(#[from] AuthError),
    #[error("runtime control-socket validation failed")]
    RuntimePath(#[from] RuntimePathError),
    #[error("request failed protocol validation")]
    InvalidRequest(#[source] ProtocolValidationError),
    #[error("response failed protocol validation")]
    InvalidResponse(#[source] ProtocolValidationError),
    #[error("response request_id {actual} does not match request {expected}")]
    RequestIdMismatch { expected: Uuid, actual: Uuid },
    #[error("control frame failed")]
    Frame(#[from] FrameError),
}

#[cfg(test)]
mod tests {
    use std::thread;

    use crate::protocol::{
        ApiError, ApiErrorCode, DaemonPingParams, DaemonPingResult, ProtocolRange, RequestBody,
        ResponseResult,
    };

    use super::*;

    fn ping_request() -> Request {
        Request::new(RequestBody::DaemonPing(DaemonPingParams {}))
    }

    fn serve_one(stream: UnixStream, response_id: Uuid, protocol: u16) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let mut stream = stream;
            authenticate_same_uid(&stream).unwrap();
            let request: Request = read_frame(&mut stream).unwrap();
            request.validate().unwrap();
            let mut response = Response::success(
                response_id,
                ResponseResult::Ping(DaemonPingResult {
                    ready: true,
                    daemon_version: "0.1.0".into(),
                    protocol: ProtocolRange::default(),
                }),
            );
            response.protocol = protocol;
            write_frame(&mut stream, &response).unwrap();
        })
    }

    #[test]
    fn blocking_client_authenticates_and_correlates_a_response() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        let request = ping_request();
        let server = serve_one(server_stream, request.request_id, 2);
        let mut client =
            BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();

        let response = client.request(&request).unwrap();
        assert_eq!(response.request_id, request.request_id);
        assert!(matches!(
            response.into_result(),
            Ok(ResponseResult::Ping(DaemonPingResult { ready: true, .. }))
        ));
        server.join().unwrap();
    }

    #[test]
    fn mismatched_response_request_id_is_rejected() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        let request = ping_request();
        let unexpected = Uuid::new_v4();
        let server = serve_one(server_stream, unexpected, 2);
        let mut client =
            BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();

        let error = client.request(&request).unwrap_err();
        assert!(matches!(
            error,
            ClientError::RequestIdMismatch { expected, actual }
                if expected == request.request_id && actual == unexpected
        ));
        server.join().unwrap();
    }

    #[test]
    fn unsupported_response_version_is_rejected() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        let request = ping_request();
        let server = serve_one(server_stream, request.request_id, 1);
        let mut client =
            BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();

        let error = client.request(&request).unwrap_err();
        assert!(matches!(
            error,
            ClientError::InvalidResponse(ProtocolValidationError::UnsupportedProtocol {
                found: 1,
                ..
            })
        ));
        server.join().unwrap();
    }

    #[test]
    fn invalid_request_is_rejected_before_writing() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        server_stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut request = ping_request();
        request.request_id = Uuid::nil();
        let mut client =
            BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();

        assert!(matches!(
            client.request(&request),
            Err(ClientError::InvalidRequest(
                ProtocolValidationError::NilRequestId
            ))
        ));
        let error = read_frame::<_, Request>(&mut server_stream).unwrap_err();
        assert!(matches!(error, FrameError::Timeout { .. }));
    }

    #[test]
    fn failure_response_remains_a_correlated_protocol_response() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        let request = ping_request();
        let request_id = request.request_id;
        let server = thread::spawn(move || {
            let mut stream = server_stream;
            let _: Request = read_frame(&mut stream).unwrap();
            write_frame(
                &mut stream,
                &Response::failure(
                    request_id,
                    ApiError::new(ApiErrorCode::ProtocolUnavailable, "missing layer shell"),
                ),
            )
            .unwrap();
        });
        let mut client =
            BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();

        let response = client.request(&request).unwrap();
        assert!(matches!(
            response.into_result(),
            Err(ApiError {
                code: ApiErrorCode::ProtocolUnavailable,
                ..
            })
        ));
        server.join().unwrap();
    }

    #[test]
    fn zero_timeout_is_rejected() {
        let (client_stream, _server_stream) = UnixStream::pair().unwrap();
        assert!(matches!(
            BlockingClient::from_stream(client_stream, Duration::ZERO),
            Err(ClientError::InvalidTimeout)
        ));
    }

    #[test]
    fn response_deadline_can_be_removed_without_unbounding_writes() {
        let (client_stream, _server_stream) = UnixStream::pair().unwrap();
        let client = BlockingClient::from_stream(client_stream, DEFAULT_CONTROL_TIMEOUT).unwrap();
        client.set_read_timeout(None).unwrap();
        assert_eq!(client.stream.read_timeout().unwrap(), None);
        assert_eq!(
            client.stream.write_timeout().unwrap(),
            Some(DEFAULT_CONTROL_TIMEOUT)
        );
    }
}
