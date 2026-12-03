//! Maps what the network and the server's replies say onto the three kinds
//! of [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::ConnectError;

use crate::reply::Reply;

/// DNS, TCP, TLS or a timeout: the connection is gone or never was.
pub(crate) fn no_connection(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, message)
}

/// The server said something unexpected or refused a command.
pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// A failed read or write. TLS failures (an untrusted or mismatched
/// certificate, a bad handshake) arrive here too, as `io::Error`s wrapping
/// rustls's; a certificate that is not trusted is told apart, with the
/// fingerprint that pins it.
pub(crate) fn from_io(error: &io::Error) -> RemoteError {
    if let Some(untrusted) = fluxmail_net::untrusted(error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            no_connection("timed out waiting for the server")
        }
        _ => no_connection(format!("network error: {error}")),
    }
}

/// Maps a transport setup failure to the engine's error types.
pub(crate) fn from_connect(error: ConnectError) -> RemoteError {
    match error {
        ConnectError::Socket(error) => from_io(&error),
        ConnectError::AlreadyEncrypted => protocol(error.to_string()),
        // The certificate the account was set up with cannot be used.
        ConnectError::Identity(_) => RemoteError::new(RemoteErrorKind::Rejected, error.to_string()),
        _ => no_connection(error.to_string()),
    }
}

/// What a refusing reply means for the account. A 4xx is the server's
/// "not now" (RFC 5321 section 4.2.1); 530, 534, 535 and 538 are the
/// codes of RFC 4954 and RFC 5321 for credentials the server does not
/// take or requires; anything else is a refusal that retrying will not
/// change.
pub(crate) fn kind_of(code: u16) -> RemoteErrorKind {
    match code {
        400..=499 => RemoteErrorKind::Unreachable,
        530 | 534 | 535 | 538 => RemoteErrorKind::Rejected,
        _ => RemoteErrorKind::Protocol,
    }
}

/// A reply that refuses the command it answers, or is not the one the
/// exchange needs. `what` says what was refused.
pub(crate) fn refusal(what: &str, reply: &Reply) -> RemoteError {
    RemoteError::new(kind_of(reply.code), format!("{what}: {reply}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_map_to_the_kinds_the_engine_acts_on() {
        assert_eq!(kind_of(421), RemoteErrorKind::Unreachable);
        assert_eq!(kind_of(451), RemoteErrorKind::Unreachable);
        for code in [530, 534, 535, 538] {
            assert_eq!(kind_of(code), RemoteErrorKind::Rejected, "{code}");
        }
        for code in [500, 501, 503, 550, 552, 554] {
            assert_eq!(kind_of(code), RemoteErrorKind::Protocol, "{code}");
        }
    }
}
