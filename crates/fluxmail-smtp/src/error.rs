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

/// Something in the request is wrong, and nothing was sent about it: an
/// address that cannot be used.
pub(crate) fn invalid(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::InvalidInput, message)
}

/// The server, or the connection to it, cannot do what the message asks.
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

/// The step of a mail transaction that a refusing reply answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// `MAIL FROM`.
    Sender,
    /// `RCPT TO`.
    Recipient,
    /// `DATA`, `BDAT` and the end of the message.
    Message,
}

/// What a refusing reply to a step of a mail transaction means, by its
/// enhanced status code (RFC 3463) where it has one.
///
/// A 4xx is the server's "not now" ([`RemoteErrorKind::Deferred`]), except
/// 421, which is the server closing the connection. Among the final
/// refusals, subject 1 (addressing) on the sender or a recipient names an
/// address the server cannot take ([`RemoteErrorKind::InvalidInput`]), and
/// subject 7 (security and policy) there means this login may not send
/// that way ([`RemoteErrorKind::Rejected`]). At the message itself a policy
/// refusal is about the content, which another login would not change: it
/// is a plain refusal, unless the detail says it is about the login
/// (5.7.8 to 5.7.14: credentials, mechanism, encryption, account).
pub(crate) fn classify(reply: &Reply, stage: Stage) -> RemoteErrorKind {
    match reply.code {
        421 => RemoteErrorKind::Unreachable,
        400..=499 => RemoteErrorKind::Deferred,
        500..=599 => match reply.enhanced() {
            Some(code) if code.class == 5 && code.subject == 1 && stage != Stage::Message => {
                RemoteErrorKind::InvalidInput
            }
            Some(code)
                if code.class == 5
                    && code.subject == 7
                    && (stage != Stage::Message || (8..=14).contains(&code.detail)) =>
            {
                RemoteErrorKind::Rejected
            }
            _ => kind_of(reply.code),
        },
        _ => kind_of(reply.code),
    }
}

/// A reply that refuses a step of the mail transaction. `what` says what
/// was refused.
pub(crate) fn transaction_refusal(what: &str, reply: &Reply, stage: Stage) -> RemoteError {
    RemoteError::new(classify(reply, stage), format!("{what}: {reply}"))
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

    fn reply(code: u16, text: &str) -> Reply {
        Reply {
            code,
            lines: vec![text.to_owned()],
        }
    }

    #[test]
    fn enhanced_codes_tell_a_wrong_address_from_a_refused_login_from_a_refused_message() {
        use RemoteErrorKind::{Deferred, InvalidInput, Protocol, Rejected, Unreachable};
        use Stage::{Message, Recipient, Sender};
        let cases = [
            // Addressing: the person has to change the address.
            (reply(550, "5.1.1 no such user"), Recipient, InvalidInput),
            (reply(553, "5.1.3 bad syntax"), Recipient, InvalidInput),
            (reply(550, "5.1.8 bad sender system"), Sender, InvalidInput),
            // Security and policy on the envelope: this login may not send.
            (reply(550, "5.7.1 relay access denied"), Recipient, Rejected),
            (reply(553, "5.7.1 not owned by user"), Sender, Rejected),
            // At the message the content is judged, not the login.
            (reply(554, "5.7.1 rejected as spam"), Message, Protocol),
            (reply(550, "5.7.9 mechanism too weak"), Message, Rejected),
            // An address problem has no meaning at the message.
            (reply(550, "5.1.1 no such user"), Message, Protocol),
            // Other final refusals, and codes without an enhanced code.
            (reply(552, "5.2.2 mailbox full"), Recipient, Protocol),
            (reply(550, "no such user"), Recipient, Protocol),
            (reply(530, "authentication required"), Sender, Rejected),
            // Temporary: try again later. 421 is the connection going away.
            (reply(451, "4.7.1 greylisted"), Recipient, Deferred),
            (reply(450, "4.2.1 mailbox busy"), Recipient, Deferred),
            (reply(421, "4.3.2 shutting down"), Sender, Unreachable),
            // A 4xx code with a final-looking text is still the server's
            // "not now"; a 5xx code with a 4.x.x text is still final.
            (reply(451, "5.1.1 odd"), Recipient, Deferred),
            (reply(550, "4.1.1 odd"), Recipient, Protocol),
        ];
        for (reply, stage, kind) in cases {
            assert_eq!(classify(&reply, stage), kind, "{reply} at {stage:?}");
        }
    }
}
