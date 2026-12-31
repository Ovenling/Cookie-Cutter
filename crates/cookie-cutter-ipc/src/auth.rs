use std::os::fd::AsFd;

use thiserror::Error;

/// Linux credentials captured from a connected Unix-domain socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerCredentials {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// Failure to query or authenticate a Unix-domain peer.
#[derive(Debug, Error)]
pub enum AuthError {
    #[error("could not query Unix peer credentials")]
    CredentialQuery(#[source] rustix::io::Errno),
    #[error("peer process {pid} has uid {actual_uid}, expected uid {expected_uid}")]
    UnexpectedUid {
        expected_uid: u32,
        actual_uid: u32,
        pid: i32,
    },
}

/// Reads Linux `SO_PEERCRED` from a connected Unix-domain socket.
///
/// # Errors
///
/// Returns [`AuthError::CredentialQuery`] when the descriptor is not a
/// connected Unix-domain socket or the kernel rejects the credential query.
pub fn peer_credentials<Fd: AsFd>(socket: Fd) -> Result<PeerCredentials, AuthError> {
    let credentials =
        rustix::net::sockopt::socket_peercred(socket).map_err(AuthError::CredentialQuery)?;
    Ok(PeerCredentials {
        pid: credentials.pid.as_raw_pid(),
        uid: credentials.uid.as_raw(),
        gid: credentials.gid.as_raw(),
    })
}

/// Requires the connected peer to have `expected_uid`.
///
/// # Errors
///
/// Returns a credential-query error or [`AuthError::UnexpectedUid`] when the
/// kernel-reported UID does not match `expected_uid`.
pub fn authenticate_uid<Fd: AsFd>(
    socket: Fd,
    expected_uid: u32,
) -> Result<PeerCredentials, AuthError> {
    let credentials = peer_credentials(socket)?;
    if credentials.uid == expected_uid {
        Ok(credentials)
    } else {
        Err(AuthError::UnexpectedUid {
            expected_uid,
            actual_uid: credentials.uid,
            pid: credentials.pid,
        })
    }
}

/// Requires the connected peer to have the daemon/client process's effective
/// user ID.
///
/// # Errors
///
/// Returns a credential-query error or [`AuthError::UnexpectedUid`] when the
/// peer does not have the process's effective UID.
pub fn authenticate_same_uid<Fd: AsFd>(socket: Fd) -> Result<PeerCredentials, AuthError> {
    authenticate_uid(socket, rustix::process::geteuid().as_raw())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn unix_stream_pair_reports_and_accepts_the_current_uid() {
        let (left, right) = UnixStream::pair().unwrap();
        let expected_uid = rustix::process::geteuid().as_raw();

        let left_credentials = authenticate_same_uid(&left).unwrap();
        let right_credentials = authenticate_same_uid(&right).unwrap();
        assert_eq!(left_credentials.uid, expected_uid);
        assert_eq!(right_credentials.uid, expected_uid);
        assert_eq!(
            left_credentials.pid,
            i32::try_from(std::process::id()).unwrap()
        );
    }

    #[test]
    fn unexpected_uid_is_rejected_without_reading_application_bytes() {
        let (left, _right) = UnixStream::pair().unwrap();
        let actual_uid = rustix::process::geteuid().as_raw();
        let impossible_expected = actual_uid.wrapping_add(1);

        let error = authenticate_uid(&left, impossible_expected).unwrap_err();
        assert!(matches!(
            error,
            AuthError::UnexpectedUid {
                expected_uid,
                actual_uid: observed,
                ..
            } if expected_uid == impossible_expected && observed == actual_uid
        ));
    }
}
