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

/// The server lacks an extension the request needs.
pub(crate) fn unsupported(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unsupported, message)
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
        // The certificate the account was set up with cannot be used.
        ConnectError::Identity(_) => rejected(error.to_string()),
        _ => no_connection(error.to_string()),
    }
}

/// The error of a command the server did not answer `OK`; `None` for `OK`.
/// `NO` and `BAD` leave the session usable. The response code of a `NO`
/// (RFC 5530) says why: a missing permission and a full quota are errors of
/// their own kind, a server that cannot do it just now did nothing and may be
/// asked again later, and the other codes get a message that names the cause.
pub(crate) fn refusal(completion: &Completion) -> Option<RemoteError> {
    let text = &completion.text;
    match completion.status {
        Status::Ok => None,
        Status::No => {
            let code = code_name(completion);
            Some(match code {
                Some("NOPERM") => RemoteError::new(
                    RemoteErrorKind::Denied,
                    format!("the server denies the account this: {text}"),
                ),
                Some("OVERQUOTA" | "LIMIT" | "MESSAGELIMIT") => RemoteError::new(
                    RemoteErrorKind::OverQuota,
                    format!("the account's quota or a limit of the server is reached: {text}"),
                ),
                Some(name) if TEMPORARY_CODES.contains(&name) => RemoteError::new(
                    RemoteErrorKind::Deferred,
                    format!("the server cannot do this right now: {text}"),
                ),
                _ => match code.and_then(cause) {
                    Some(cause) => protocol(format!("{cause}: {text}")),
                    None => protocol(format!("the server refused the command: {text}")),
                },
            })
        }
        // RFC 9586: a command with message numbers after UIDONLY is enabled.
        Status::Bad if code_name(completion) == Some("UIDREQUIRED") => Some(protocol(format!(
            "the server takes only uids (UIDONLY) but the command used message numbers: {text}"
        ))),
        Status::Bad | Status::Bye | Status::PreAuth => Some(protocol(format!(
            "the server did not accept the command: {text}"
        ))),
    }
}

/// The name of the response code of an answer that this crate has no
/// variant of, in uppercase.
fn code_name(completion: &Completion) -> Option<&str> {
    match &completion.code {
        Some(Code::Other(name)) => Some(name.as_str()),
        Some(Code::MessageLimit(_)) => Some("MESSAGELIMIT"),
        _ => None,
    }
}

/// Whether a `NO` to a `FETCH` may blame one of the messages it names rather
/// than the command or the server's state: then the others can still be
/// asked for.
pub(crate) fn may_blame_a_message(completion: &Completion) -> bool {
    completion.status == Status::No
        && refusal(completion).is_some_and(|error| error.kind == RemoteErrorKind::Protocol)
}

/// What a response code says went wrong, for the codes a person can act on.
fn cause(name: &str) -> Option<&'static str> {
    Some(match name {
        "TRYCREATE" => "the mailbox does not exist yet",
        "NONEXISTENT" => "the mailbox does not exist",
        "ALREADYEXISTS" => "the mailbox already exists",
        "READ-ONLY" => "the mailbox is read-only",
        "CLOSED" => "the mailbox was closed by the server",
        "CANNOT" => "the server cannot do this",
        "CORRUPTION" => "the server found its data corrupt",
        "EXPIRED" => "the server's data or the authentication has expired",
        "CONTACTADMIN" => "the server asks to contact its administrator",
        "PRIVACYREQUIRED" => "the server requires an encrypted connection for this",
        "INPROGRESS" => "the server is still busy with an earlier command",
        "BADURL" => "the server could not resolve a URL of the command",
        "TOOBIG" => "the message is larger than the server takes",
        _ => return None,
    })
}

/// Whether the server refused the command because the mailbox is not there
/// (`NO [TRYCREATE]`, RFC 3501): the client may create it and try again.
pub(crate) fn needs_mailbox(completion: &Completion) -> bool {
    completion.status == Status::No && code_name(completion) == Some("TRYCREATE")
}

/// The RFC 5530 response codes that blame the server's state of the moment
/// (a backend that is down, a locked mailbox, a bug), not the command.
const TEMPORARY_CODES: [&str; 3] = ["UNAVAILABLE", "INUSE", "SERVERBUG"];

/// What servers say, in lowercase, when a login fails only because the
/// account has too many connections open. Gmail sends it as an `ALERT` and
/// others without any code, just like a wrong password, so only the words
/// tell the two apart.
const CONNECTION_LIMIT_TEXTS: [&str; 4] = [
    "too many simultaneous connections",
    "too many connections",
    "too many open connections",
    "maximum number of connections",
];

/// Whether a refused login names the limit of open connections as its cause.
fn too_many_connections(completion: &Completion) -> bool {
    let text = completion.text.to_ascii_lowercase();
    matches!(code_name(completion), None | Some("ALERT"))
        && CONNECTION_LIMIT_TEXTS
            .iter()
            .any(|limit| text.contains(limit))
}

/// A failure of `LOGIN` or `AUTHENTICATE`: a `NO` or `BAD` answer means the
/// server did not take the credentials, unless its code or text says
/// otherwise: the server cannot take any login now, or not one more
/// connection of this account (a connection problem), or it will not
/// let this account in whatever it types (`AUTHORIZATIONFAILED`, an expired
/// account, an administrator's block, a connection that is not private):
/// new credentials do not help, so that is [`RemoteErrorKind::Denied`]
/// with the server's own words.
pub(crate) fn refused_login(completion: &Completion) -> RemoteError {
    let text = &completion.text;
    match code_name(completion) {
        Some(name) if name == "LIMIT" || TEMPORARY_CODES.contains(&name) => {
            no_connection(format!("the server cannot log anyone in right now: {text}"))
        }
        _ if too_many_connections(completion) => {
            no_connection(format!("the account has too many connections open: {text}"))
        }
        Some("AUTHORIZATIONFAILED") => RemoteError::new(
            RemoteErrorKind::Denied,
            format!("the account is not authorized to log in: {text}"),
        ),
        Some(name @ ("EXPIRED" | "CONTACTADMIN" | "PRIVACYREQUIRED")) => RemoteError::new(
            RemoteErrorKind::Denied,
            format!(
                "{}: {text}",
                cause(name).unwrap_or("the server will not log this account in")
            ),
        ),
        _ => rejected(format!("the server refused the login: {text}")),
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

#[cfg(test)]
mod code_tests {
    use fluxmail_engine::RemoteErrorKind;

    use super::{needs_mailbox, refusal, refused_login};
    use crate::response::{Code, Completion, Status};

    fn no(code: &str, text: &str) -> Completion {
        Completion {
            status: Status::No,
            code: Some(Code::Other(code.to_owned())),
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_missing_permission_and_a_full_quota_are_errors_of_their_own_kind() {
        let denied = refusal(&no("NOPERM", "Access denied")).unwrap();
        assert_eq!(denied.kind, RemoteErrorKind::Denied);
        assert!(denied.message.contains("Access denied"));
        for code in ["OVERQUOTA", "LIMIT"] {
            let full = refusal(&no(code, "Mailbox full")).unwrap();
            assert_eq!(full.kind, RemoteErrorKind::OverQuota, "{code}");
        }
    }

    #[test]
    fn a_server_that_cannot_do_it_now_is_asked_again_later() {
        for code in ["UNAVAILABLE", "INUSE", "SERVERBUG"] {
            let error = refusal(&no(code, "Mailbox locked")).unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Deferred, "{code}");
            assert!(!error.is_refusal(), "{code}");
            assert!(error.message.contains("Mailbox locked"), "{code}");
        }
    }

    #[test]
    fn the_other_codes_name_their_cause() {
        for (code, cause) in [
            ("READ-ONLY", "read-only"),
            ("CLOSED", "closed"),
            ("NONEXISTENT", "does not exist"),
            ("ALREADYEXISTS", "already exists"),
            ("CANNOT", "cannot"),
            ("CORRUPTION", "corrupt"),
            ("EXPIRED", "expired"),
            ("CONTACTADMIN", "administrator"),
            ("PRIVACYREQUIRED", "encrypted"),
            ("INPROGRESS", "busy"),
            ("TRYCREATE", "does not exist yet"),
        ] {
            let error = refusal(&no(code, "server text")).unwrap();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{code}");
            assert!(error.message.contains(cause), "{code}: {}", error.message);
            assert!(error.message.contains("server text"), "{code}");
        }
        let plain = Completion {
            code: None,
            ..no("", "nope")
        };
        assert!(refusal(&plain).unwrap().message.contains("refused"));
    }

    #[test]
    fn a_message_number_after_uidonly_is_a_protocol_error() {
        let bad = Completion {
            status: Status::Bad,
            ..no(
                "UIDREQUIRED",
                "Message numbers are not allowed once UIDONLY is enabled",
            )
        };
        let error = refusal(&bad).unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("UIDONLY"), "{}", error.message);
        assert!(error.message.contains("not allowed"), "{}", error.message);
    }

    #[test]
    fn only_trycreate_asks_for_the_mailbox() {
        assert!(needs_mailbox(&no("TRYCREATE", "no such mailbox")));
        assert!(!needs_mailbox(&no("NONEXISTENT", "no such mailbox")));
    }

    #[test]
    fn a_login_the_server_blocks_is_not_a_wrong_password() {
        assert_eq!(
            refused_login(&no("AUTHENTICATIONFAILED", "bad")).kind,
            RemoteErrorKind::Rejected
        );
        assert_eq!(
            refused_login(&no("AUTHORIZATIONFAILED", "not you")).kind,
            RemoteErrorKind::Denied
        );
        for code in ["EXPIRED", "CONTACTADMIN", "PRIVACYREQUIRED"] {
            let error = refused_login(&no(code, "see your admin"));
            assert_eq!(error.kind, RemoteErrorKind::Denied, "{code}");
            assert!(error.message.contains("see your admin"), "{code}");
        }
        for code in ["UNAVAILABLE", "INUSE", "LIMIT", "SERVERBUG"] {
            assert_eq!(
                refused_login(&no(code, "later")).kind,
                RemoteErrorKind::Unreachable,
                "{code}"
            );
        }
        assert_eq!(
            refused_login(&Completion {
                code: None,
                ..no("", "wrong")
            })
            .kind,
            RemoteErrorKind::Rejected
        );
    }

    #[test]
    fn only_a_named_connection_limit_excuses_a_refused_login() {
        let gmail = "Too many simultaneous connections. (Failure)";
        let coded = no("ALERT", gmail);
        let bare = Completion {
            code: None,
            ..no("", "Maximum number of connections from user+IP exceeded")
        };
        for limited in [coded, bare] {
            let error = refused_login(&limited);
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{limited:?}");
            assert!(error.message.contains(&limited.text), "{}", error.message);
        }
        for (code, text) in [
            ("ALERT", "Invalid credentials (Failure)"),
            ("ALERT", "Application-specific password required"),
            ("ALERT", "Too many login failures"),
            ("AUTHENTICATIONFAILED", gmail),
        ] {
            assert_eq!(
                refused_login(&no(code, text)).kind,
                RemoteErrorKind::Rejected,
                "{code} {text}"
            );
        }
    }
}
