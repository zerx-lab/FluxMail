//! Maps what the network and the server's answers report onto the three
//! kinds of [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::ConnectError;

use crate::response::{Code, Completion, Status};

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
/// rustls's; a certificate that is not trusted is told apart, with the
/// fingerprint that pins it. A connection the server closed is not an I/O
/// failure of ours, and says so.
pub(crate) fn from_io(error: &io::Error) -> RemoteError {
    if let Some(untrusted) = fluxmail_net::untrusted(error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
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
        // The certificate the account was set up with cannot be used.
        ConnectError::Identity(_) => rejected(error.to_string()),
        _ => no_connection(error.to_string()),
    }
}

/// The error of a command the server did not answer `OK`; `None` for `OK`.
/// `NO` and `BAD` leave the session usable.
pub(crate) fn refusal(completion: &Completion) -> Option<RemoteError> {
    match completion.status {
        Status::Ok => None,
        Status::No => Some(protocol(format!(
            "the server refused the command: {}",
            completion.text
        ))),
        Status::Bad | Status::Bye | Status::PreAuth => Some(protocol(format!(
            "the server did not accept the command: {}",
            completion.text
        ))),
    }
}

/// The RFC 5530 response codes that say the server cannot log anyone in
/// right now, whoever they are.
const TEMPORARY_LOGIN_CODES: [&str; 4] = ["UNAVAILABLE", "INUSE", "LIMIT", "SERVERBUG"];

/// A failure of `LOGIN` or `AUTHENTICATE`: a `NO` or `BAD` answer means the
/// server did not take the credentials, unless it carries a code that says
/// the server cannot take any login now.
pub(crate) fn refused_login(completion: &Completion) -> RemoteError {
    let temporary = matches!(
        &completion.code,
        Some(Code::Other(name)) if TEMPORARY_LOGIN_CODES.contains(&name.as_str())
    );
    if temporary {
        no_connection(format!(
            "the server cannot log anyone in right now: {}",
            completion.text
        ))
    } else {
        rejected(format!("the server refused the login: {}", completion.text))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use fluxmail_engine::RemoteErrorKind;

    use super::from_io;

    #[test]
    fn timeouts_read_as_such_and_are_unreachable() {
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
            let error = from_io(&io::Error::from(kind));
            assert_eq!(error.kind, RemoteErrorKind::Unreachable);
            assert_eq!(error.message, "timed out waiting for the server");
        }
    }

    #[test]
    fn dropped_connections_are_unreachable() {
        let reset = from_io(&io::Error::from(io::ErrorKind::ConnectionReset));
        assert_eq!(reset.kind, RemoteErrorKind::Unreachable);
        let lost = from_io(&io::Error::from(io::ErrorKind::UnexpectedEof));
        assert_eq!(lost.kind, RemoteErrorKind::Unreachable);
        assert_eq!(lost.message, "the server closed the connection");
    }
}
