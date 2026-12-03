//! Maps what the network and the server report onto the three kinds of
//! [`RemoteError`] the engine acts on.

use std::io;
use std::time::Duration;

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

/// The server lacks a command the request needs.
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
        ConnectError::Identity(_) => rejected(error.to_string()),
        _ => no_connection(error.to_string()),
    }
}

/// How long to wait before signing in again after `[IN-USE]`: another
/// session holds the maildrop, and most are over within a minute.
const IN_USE_WAIT: Duration = Duration::from_secs(60);

/// How long to wait after `[SYS/TEMP]`, and after `[LOGIN-DELAY]` from a
/// server that did not announce its delay.
const TEMPORARY_WAIT: Duration = Duration::from_secs(5 * 60);

/// The text of an `-ERR` answer as an error. `login` says the command was
/// one of the sign-in: a refusal then means the credentials, unless a
/// response code (RFC 3206) says otherwise. `login_delay` is what the
/// server announced with `LOGIN-DELAY` (RFC 2449).
///
/// - `[IN-USE]`, `[LOGIN-DELAY]` and `[SYS/TEMP]`: the server cannot serve
///   anyone now, so retrying later may help (`Unreachable`, with the wait
///   the code suggests: a minute, the announced delay, five minutes).
/// - `[AUTH]` and any refusal of a sign-in command: `Rejected`.
/// - Anything else, `[SYS/PERM]` included: `Protocol`.
pub(crate) fn from_err(text: &str, login: bool, login_delay: Option<Duration>) -> RemoteError {
    let message = if text.is_empty() {
        "the server answered -ERR".to_owned()
    } else {
        format!("the server answered -ERR {text}")
    };
    let code = response_code(text);
    let is = |name: &str| code.is_some_and(|code| code.eq_ignore_ascii_case(name));
    if is("SYS/PERM") {
        protocol(message)
    } else if is("IN-USE") {
        no_connection(message).with_retry_after(IN_USE_WAIT)
    } else if is("LOGIN-DELAY") {
        no_connection(message).with_retry_after(login_delay.unwrap_or(TEMPORARY_WAIT))
    } else if is("SYS/TEMP") {
        no_connection(message).with_retry_after(TEMPORARY_WAIT)
    } else if is("AUTH") || login {
        rejected(message)
    } else {
        protocol(message)
    }
}

/// The `[CODE]` an answer starts with, without the brackets.
fn response_code(text: &str) -> Option<&str> {
    let (code, _) = text.strip_prefix('[')?.split_once(']')?;
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(text: &str, login: bool) -> RemoteErrorKind {
        from_err(text, login, None).kind
    }

    #[test]
    fn auth_code_and_login_refusals_are_rejections() {
        assert_eq!(
            kind("[AUTH] bad password", false),
            RemoteErrorKind::Rejected
        );
        assert_eq!(kind("[auth] bad password", true), RemoteErrorKind::Rejected);
        assert_eq!(kind("no such user", true), RemoteErrorKind::Rejected);
    }

    #[test]
    fn temporary_codes_are_unreachable_even_at_login() {
        for text in [
            "[SYS/TEMP] try later",
            "[IN-USE] locked",
            "[LOGIN-DELAY] wait",
        ] {
            assert_eq!(kind(text, true), RemoteErrorKind::Unreachable, "{text}");
            assert_eq!(kind(text, false), RemoteErrorKind::Unreachable, "{text}");
        }
    }

    #[test]
    fn temporary_codes_say_how_long_to_wait() {
        let wait = |text, delay| from_err(text, true, delay).retry_after;
        assert_eq!(wait("[IN-USE] locked", None), Some(IN_USE_WAIT));
        assert_eq!(wait("[SYS/TEMP] later", None), Some(TEMPORARY_WAIT));
        assert_eq!(wait("[LOGIN-DELAY] soon", None), Some(TEMPORARY_WAIT));
        // The server's own figure wins for LOGIN-DELAY, and only there.
        let announced = Some(Duration::from_secs(900));
        assert_eq!(wait("[login-delay] soon", announced), announced);
        assert_eq!(wait("[IN-USE] locked", announced), Some(IN_USE_WAIT));
        assert_eq!(wait("[AUTH] no", announced), None);
        assert_eq!(wait("[SYS/PERM] broken", announced), None);
    }

    #[test]
    fn everything_else_is_a_protocol_error() {
        assert_eq!(kind("no such message", false), RemoteErrorKind::Protocol);
        assert_eq!(kind("", false), RemoteErrorKind::Protocol);
        assert_eq!(kind("[SYS/PERM] broken", true), RemoteErrorKind::Protocol);
        assert_eq!(kind("[unclosed", false), RemoteErrorKind::Protocol);
    }
}
