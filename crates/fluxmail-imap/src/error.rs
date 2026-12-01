//! Maps what the network and the `imap` crate report onto the three kinds
//! of [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};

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
        _ => no_connection(format!("network error: {error}")),
    }
}

/// A failure of an ordinary command. `BYE` is the server hanging up, so it
/// ends the session like a dropped connection; `NO` and `BAD` leave the
/// session usable.
pub(crate) fn from_imap(error: imap::Error) -> RemoteError {
    match error {
        imap::Error::Io(error) => from_io(&error),
        imap::Error::ConnectionLost => no_connection("the server closed the connection"),
        imap::Error::Bye(bye) => {
            no_connection(format!("the server ended the session: {}", bye.information))
        }
        imap::Error::No(no) => protocol(format!(
            "the server refused the command: {}",
            no.information
        )),
        imap::Error::Bad(bad) => protocol(format!(
            "the server did not accept the command: {}",
            bad.information
        )),
        other => protocol(other.to_string()),
    }
}

/// The RFC 5530 response codes that say the server cannot log anyone in
/// right now, whoever they are. `imap-proto` has no variant for them, so
/// they stay in front of the answer's text.
const TEMPORARY_LOGIN_CODES: [&str; 4] = ["[UNAVAILABLE]", "[INUSE]", "[LIMIT]", "[SERVERBUG]"];

/// A failure of `LOGIN` or `AUTHENTICATE`: a `NO` or `BAD` answer means the
/// server did not take the credentials, unless it carries a code that says
/// the server cannot take any login now.
pub(crate) fn from_login(error: imap::Error) -> RemoteError {
    match error {
        imap::Error::No(no) => refused_login(&no.information),
        imap::Error::Bad(bad) => refused_login(&bad.information),
        other => from_imap(other),
    }
}

fn refused_login(information: &str) -> RemoteError {
    let temporary = TEMPORARY_LOGIN_CODES.iter().any(|code| {
        information
            .get(..code.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(code))
    });
    if temporary {
        no_connection(format!(
            "the server cannot log anyone in right now: {information}"
        ))
    } else {
        rejected(format!("the server refused the login: {information}"))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use fluxmail_engine::RemoteErrorKind;

    use super::{from_imap, from_io};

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
        let reset = from_imap(imap::Error::Io(io::Error::from(
            io::ErrorKind::ConnectionReset,
        )));
        assert_eq!(reset.kind, RemoteErrorKind::Unreachable);
        let lost = from_imap(imap::Error::ConnectionLost);
        assert_eq!(lost.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn unparsable_answers_are_protocol_errors() {
        let error = from_imap(imap::Error::MissingStatusResponse);
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }
}
