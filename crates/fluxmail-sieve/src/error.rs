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

/// A failed read or write. TLS failures (an untrusted or mismatched
/// certificate, a bad handshake) arrive here too, as `io::Error`s wrapping
/// rustls's.
pub(crate) fn from_io(error: &io::Error) -> RemoteError {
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
        _ => no_connection(error.to_string()),
    }
}
