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
/// fingerprint that pins it. A server that shares no TLS version or cipher
/// suite with us is asked again like one that is away, but the reason says
/// so.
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

/// How RFC 1939 words the refusal of a sign-in whose credentials are right,
/// but whose maildrop another session holds. Servers without response codes
/// say it this way, often after a session that broke off.
const LOCKED: [&str; 2] = ["unable to lock maildrop", "maildrop already locked"];

/// Words of a refused sign-in that names, among its reasons, one that passes
/// by itself: QQ answers a wrong password, too many sign-ins and a busy
/// server with one text.
const MAY_PASS: [&str; 2] = ["frequency limited", "system is busy"];

/// How long to wait before signing in again after such a refusal: QQ asks
/// for 10 to 15 minutes.
const THROTTLED_WAIT: Duration = Duration::from_secs(15 * 60);

/// What the server announced that tells how to read its refusals.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Announced {
    /// `LOGIN-DELAY` (RFC 2449): the wait `[LOGIN-DELAY]` asks for.
    pub(crate) login_delay: Option<Duration>,
    /// `AUTH-RESP-CODE` (RFC 3206): every refusal that is about the
    /// credentials carries `[AUTH]`.
    pub(crate) auth_codes: bool,
}

/// The text of an `-ERR` answer as an error. `login` says the command was
/// one of the sign-in: a refusal then means the credentials, unless a
/// response code (RFC 3206), the words of RFC 1939 for a locked maildrop or
/// what the server `announced` say otherwise.
///
/// - `[IN-USE]` or a locked maildrop, `[LOGIN-DELAY]` and `[SYS/TEMP]`: the
///   server cannot serve anyone now, so retrying later may help
///   (`Unreachable`, with the wait that suggests: a minute, the announced
///   delay, five minutes).
/// - `[AUTH]`, and any other refusal of a sign-in command by a server that
///   does not promise that code: `Rejected`. When its words leave open that
///   it was not about the credentials, with the wait before trying them
///   again.
/// - Anything else, `[SYS/PERM]` included: `Protocol`.
pub(crate) fn from_err(text: &str, login: bool, announced: Announced) -> RemoteError {
    let message = if text.is_empty() {
        "the server answered -ERR".to_owned()
    } else {
        format!("the server answered -ERR {text}")
    };
    let code = response_code(text);
    let is = |name: &str| code.is_some_and(|code| code.eq_ignore_ascii_case(name));
    if is("SYS/PERM") {
        protocol(message)
    } else if is("LOGIN-DELAY") {
        no_connection(message).with_retry_after(announced.login_delay.unwrap_or(TEMPORARY_WAIT))
    } else if is("SYS/TEMP") {
        no_connection(message).with_retry_after(TEMPORARY_WAIT)
    } else if is("IN-USE") || (login && !is("AUTH") && says(text, &LOCKED)) {
        no_connection(message).with_retry_after(IN_USE_WAIT)
    } else if is("AUTH") || (login && !announced.auth_codes) {
        let error = rejected(message);
        if says(text, &MAY_PASS) {
            error.with_retry_after(THROTTLED_WAIT)
        } else {
            error
        }
    } else {
        protocol(message)
    }
}

fn says(text: &str, phrases: &[&str]) -> bool {
    let text = text.to_ascii_lowercase();
    phrases.iter().any(|words| text.contains(words))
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
        from_err(text, login, Announced::default()).kind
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
        let wait = |text, login_delay| {
            let announced = Announced {
                login_delay,
                ..Announced::default()
            };
            from_err(text, true, announced).retry_after
        };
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
    fn a_locked_maildrop_is_no_refusal_of_the_credentials() {
        for text in [
            "maildrop already locked",
            "unable to lock maildrop",
            "Unable to lock maildrop, try again",
        ] {
            let error = from_err(text, true, Announced::default());
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{text}");
            assert_eq!(error.retry_after, Some(IN_USE_WAIT), "{text}");
        }
        // Other words about locks can be about the account.
        assert_eq!(kind("account locked", true), RemoteErrorKind::Rejected);
        // The code says what the refusal is about, whatever the words.
        assert_eq!(
            kind("[AUTH] unable to lock maildrop", true),
            RemoteErrorKind::Rejected
        );
    }

    #[test]
    fn a_server_that_promises_auth_codes_means_the_credentials_only_with_one() {
        let announced = Announced {
            auth_codes: true,
            ..Announced::default()
        };
        let kind = |text| from_err(text, true, announced).kind;
        assert_eq!(kind("[AUTH] bad password"), RemoteErrorKind::Rejected);
        assert_eq!(kind("internal error"), RemoteErrorKind::Protocol);
        assert_eq!(
            kind("maildrop already locked"),
            RemoteErrorKind::Unreachable
        );
    }

    #[test]
    fn a_refusal_that_names_a_passing_reason_says_when_to_try_again() {
        // QQ's one text for a wrong password, a login limit and a busy server.
        let text = "Login fail. Account is abnormal, service is not open, password is \
                    incorrect, login frequency limited, or system is busy.";
        let error = from_err(text, true, Announced::default());
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        assert_eq!(error.retry_after, Some(THROTTLED_WAIT));
        assert_eq!(
            from_err("password is incorrect", true, Announced::default()).retry_after,
            None
        );
    }

    #[test]
    fn everything_else_is_a_protocol_error() {
        assert_eq!(kind("no such message", false), RemoteErrorKind::Protocol);
        assert_eq!(kind("", false), RemoteErrorKind::Protocol);
        assert_eq!(kind("[SYS/PERM] broken", true), RemoteErrorKind::Protocol);
        assert_eq!(kind("[unclosed", false), RemoteErrorKind::Protocol);
    }
}
