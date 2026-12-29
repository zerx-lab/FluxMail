//! Maps what the network and the directory report onto the kinds of
//! [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::ConnectError;

use crate::message::LdapResult;

/// DNS, TCP, TLS (certificates included) or a timeout: the connection is
/// gone or never was.
pub(crate) fn no_connection(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, message)
}

/// The directory refused the bind, or the bind cannot be made safely.
pub(crate) fn rejected(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Rejected, message)
}

/// The request cannot be made as it is configured, such as a search filter
/// that is not one.
pub(crate) fn invalid_input(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::InvalidInput, message)
}

/// The directory said something unexpected or refused an operation.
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
    if let Some(message) = fluxmail_net::incompatible(error) {
        return no_connection(message);
    }
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            no_connection("timed out waiting for the directory")
        }
        io::ErrorKind::UnexpectedEof => no_connection("the directory closed the connection"),
        io::ErrorKind::InvalidData => protocol(error.to_string()),
        _ => no_connection(format!("network error: {error}")),
    }
}

/// Maps a transport setup failure.
pub(crate) fn from_connect(error: ConnectError) -> RemoteError {
    match error {
        ConnectError::Socket(error) => from_io(&error),
        _ => no_connection(error.to_string()),
    }
}

/// What a result code other than success means, in `what`'s words
/// ("the bind", "the search").
pub(crate) fn from_result(what: &str, result: &LdapResult) -> RemoteError {
    let detail = if result.diagnostic.is_empty() {
        String::new()
    } else {
        format!(": {}", result.diagnostic)
    };
    let (kind, reason) = match result.code {
        // inappropriateAuthentication, invalidCredentials
        48 | 49 => (
            RemoteErrorKind::Rejected,
            "the directory does not accept the login",
        ),
        // insufficientAccessRights
        50 => (RemoteErrorKind::Denied, "the directory does not allow it"),
        // busy, unavailable
        51 | 52 => (
            RemoteErrorKind::Deferred,
            "the directory cannot take it now",
        ),
        // timeLimitExceeded
        3 => (RemoteErrorKind::Deferred, "the directory ran out of time"),
        // noSuchObject
        32 => (
            RemoteErrorKind::Protocol,
            "the directory has no entry at the base DN",
        ),
        // referral
        10 => (
            RemoteErrorKind::Protocol,
            "the directory refers the request elsewhere, which a bind cannot follow",
        ),
        _ => (RemoteErrorKind::Protocol, "the directory refused it"),
    };
    RemoteError::new(
        kind,
        format!(
            "{what} failed (LDAP result {}): {reason}{detail}",
            result.code
        ),
    )
}
