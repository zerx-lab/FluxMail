//! Maps what the network and the server report onto the three kinds of
//! [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::ConnectError;

/// DNS, TCP, TLS or a timeout: the connection is gone or never was.
pub(crate) fn no_connection(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, message)
}

/// The server refused the credentials.
pub(crate) fn rejected(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Rejected, message)
}

/// The server said something unexpected or refused a command.
pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// The server refused the script it was asked to check: the person's input
/// is at fault, and so is not the connection.
pub(crate) fn invalid(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::InvalidInput, message)
}

/// The server cannot take the request now (`TRYLATER`): the same request
/// may work later.
pub(crate) fn deferred(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Deferred, message)
}

/// The server's storage for scripts is full (`QUOTA`).
pub(crate) fn over_quota(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::OverQuota, message)
}

/// The server predates the command.
pub(crate) fn unsupported(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unsupported, message)
}

/// A failed read or write. TLS failures (an untrusted or mismatched
/// certificate, a bad handshake) arrive here too, as `io::Error`s wrapping
/// rustls's; a certificate that is not trusted is told apart, with the
/// fingerprint that pins it.
pub(crate) fn from_io(error: &io::Error) -> RemoteError {
    if let Some(untrusted) = fluxmail_net::untrusted(error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
    }
    if let Some(message) = fluxmail_net::incompatible(error) {
        return no_connection(message);
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            no_connection("timed out waiting for the server")
        }
        io::ErrorKind::UnexpectedEof => no_connection("the server closed the connection"),
        _ => no_connection(format!("network error: {error}")),
    }
}

/// Maps a transport setup failure to the engine's error types.
pub(crate) fn from_connect(error: ConnectError) -> RemoteError {
    match error {
        ConnectError::Socket(error) => from_io(&error),
        ConnectError::AlreadyEncrypted => protocol(error.to_string()),
        // The certificate the account was set up with cannot be used.
        ConnectError::Identity(_) => rejected(error.to_string()),
        _ => no_connection(error.to_string()),
    }
}
