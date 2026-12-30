//! Maps what the network and the server's replies say onto the three kinds
//! of [`RemoteError`] the engine acts on.

use std::io;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::ConnectError;

use crate::reply::{Enhanced, Reply};

/// DNS, TCP, TLS or a timeout: the connection is gone or never was.
pub(crate) fn no_connection(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, message)
}

/// The server said something unexpected or refused a command.
pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// A failure before the server had the whole message. A lost connection then
/// leaves no doubt: the server drops a transaction that never ended (RFC 5321
/// section 4.1.1.4), so the message may go again later.
pub(crate) fn before_handoff(mut error: RemoteError) -> RemoteError {
    if error.kind == RemoteErrorKind::Unreachable {
        error.kind = RemoteErrorKind::Deferred;
    }
    error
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
/// fingerprint that pins it. A server that shares no TLS version or cipher
/// suite with us is asked again like one that is away, since the alert it
/// sends can have a passing cause, but the reason says so.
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
    with_status_of(
        RemoteError::new(kind_of(reply.code), format!("{what}: {reply}")),
        reply,
    )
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
/// enhanced status code (RFC 3463) where it has one. A code counts when
/// its class agrees with the reply code's: a server that does not announce
/// ENHANCEDSTATUSCODES may still lead with one, and text that only looks
/// like a code (`5.1.1` after a 4xx) says nothing.
///
/// A 4xx is the server's "not now" ([`RemoteErrorKind::Deferred`]). So is
/// 421: the server closes the connection, but it said so in place of taking
/// the message. A full mailbox or mail system (x.2.2, x.3.1; without a code,
/// 552 past the sender, and 452 at the message) is
/// [`RemoteErrorKind::OverQuota`], which waiting does not mend, unless a
/// recipient is refused for the [number](too_many_recipients) of them.
/// Among the final refusals, subject 1 (addressing) on the sender or a
/// recipient names an address the server cannot take
/// ([`RemoteErrorKind::InvalidInput`]). Subject 7 (security and policy)
/// is [`RemoteErrorKind::Denied`]: the server's policy forbids the sender,
/// the recipient or the message, and a retry would meet the same answer,
/// unless the detail says it is about the login (5.7.8 to 5.7.14:
/// credentials, mechanism, encryption, account, and the codes 530, 534,
/// 535 and 538), which is [`RemoteErrorKind::Rejected`].
pub(crate) fn classify(reply: &Reply, stage: Stage) -> RemoteErrorKind {
    if matches!(reply.code, 530 | 534 | 535 | 538) {
        return RemoteErrorKind::Rejected;
    }
    if stage == Stage::Recipient && too_many_recipients(reply) {
        return RemoteErrorKind::Deferred;
    }
    match enhanced_of(reply).map(|code| (code.class, code.subject, code.detail)) {
        Some((4 | 5, 2, 2) | (4 | 5, 3, 1)) => RemoteErrorKind::OverQuota,
        Some((5, 7, 8..=14)) => RemoteErrorKind::Rejected,
        Some((5, 7, _)) => RemoteErrorKind::Denied,
        Some((5, 1, _)) if stage != Stage::Message => RemoteErrorKind::InvalidInput,
        // The reply code alone tells what a reply says only when it leads
        // with no code of its own: 5.3.4 under a 552 is a message too big
        // for the server, not a full mailbox.
        status => {
            let uncoded = status.is_none();
            match reply.code {
                452 if uncoded => RemoteErrorKind::OverQuota,
                552 if uncoded && stage != Stage::Sender => RemoteErrorKind::OverQuota,
                400..=499 => RemoteErrorKind::Deferred,
                _ => kind_of(reply.code),
            }
        }
    }
}

/// Whether a reply refuses a recipient only because the transaction has too
/// many: 452 (RFC 5321 section 4.5.3.1.10) unless its enhanced code says
/// something else, or the code x.5.3 (RFC 3463). Older servers answer 552,
/// which the same section has clients take for a 452; a 552 is also a full
/// mailbox, so it counts only when it says that it is about the number.
pub(crate) fn too_many_recipients(reply: &Reply) -> bool {
    let status = enhanced_of(reply).map(|code| (code.subject, code.detail));
    let coded = status == Some((5, 3));
    let said = || {
        reply
            .lines
            .iter()
            .any(|line| line.to_ascii_lowercase().contains("too many recipients"))
    };
    match reply.code {
        452 => status.is_none() || coded || said(),
        552 => coded || said(),
        400..=499 => coded,
        _ => false,
    }
}

/// A reply that refuses a step of the mail transaction. `what` says what
/// was refused.
pub(crate) fn transaction_refusal(what: &str, reply: &Reply, stage: Stage) -> RemoteError {
    with_status_of(
        RemoteError::new(classify(reply, stage), format!("{what}: {reply}")),
        reply,
    )
}

/// Reports an observed 554 from `BURL ... LAST` (RFC 4468 section 4).
/// The server declined the URL, so sending the text itself may work.
pub(crate) fn url_refusal(reply: &Reply) -> RemoteError {
    with_status_of(
        unsupported(format!(
            "the server cannot take the message from its URL: {reply}"
        )),
        reply,
    )
}

/// The enhanced status code (RFC 3463) the reply leads with, when its class
/// agrees with the reply code's.
fn enhanced_of(reply: &Reply) -> Option<Enhanced> {
    reply
        .enhanced()
        .filter(|code| u16::from(code.class) == reply.code / 100)
}

/// The enhanced status code (RFC 3463) the reply leads with, as the text
/// `class.subject.detail`. A code counts when its class agrees with the
/// reply code's, as for [`classify`].
pub(crate) fn status_of(reply: &Reply) -> Option<String> {
    enhanced_of(reply).map(|code| format!("{}.{}.{}", code.class, code.subject, code.detail))
}

/// `error` carrying the enhanced status code of `reply`, when it has one.
fn with_status_of(error: RemoteError, reply: &Reply) -> RemoteError {
    match status_of(reply) {
        Some(status) => error.with_status(status),
        None => error,
    }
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
        use RemoteErrorKind::{Deferred, Denied, InvalidInput, OverQuota, Protocol, Rejected};
        use Stage::{Message, Recipient, Sender};
        let cases = [
            // Addressing: the person has to change the address.
            (reply(550, "5.1.1 no such user"), Recipient, InvalidInput),
            (reply(553, "5.1.3 bad syntax"), Recipient, InvalidInput),
            (reply(550, "5.1.8 bad sender system"), Sender, InvalidInput),
            // Security and policy: the server's policy forbids it, and
            // another try would meet the same answer.
            (reply(550, "5.7.1 relay access denied"), Recipient, Denied),
            (reply(553, "5.7.1 not owned by user"), Sender, Denied),
            (reply(554, "5.7.1 rejected as spam"), Message, Denied),
            (
                reply(550, "5.7.26 sender not authenticated"),
                Message,
                Denied,
            ),
            // What is about the login is a rejection of the login.
            (reply(550, "5.7.9 mechanism too weak"), Message, Rejected),
            (reply(554, "5.7.13 account disabled"), Sender, Rejected),
            (
                reply(530, "5.7.0 authentication required"),
                Sender,
                Rejected,
            ),
            // An address problem has no meaning at the message.
            (reply(550, "5.1.1 no such user"), Message, Protocol),
            // A full mailbox or mail system is a quota, with or without a
            // code, temporary or final: waiting does not mend it.
            (reply(552, "5.2.2 mailbox full"), Recipient, OverQuota),
            (reply(452, "4.2.2 mailbox full"), Recipient, OverQuota),
            (reply(451, "4.3.1 mail system full"), Message, OverQuota),
            (
                reply(552, "exceeded storage allocation"),
                Recipient,
                OverQuota,
            ),
            (
                reply(552, "exceeded storage allocation"),
                Message,
                OverQuota,
            ),
            (
                reply(452, "insufficient system storage"),
                Message,
                OverQuota,
            ),
            // A 452 at a recipient is too many recipients: for another try.
            // So is a 552 that says it is about their number.
            (reply(452, "too many recipients"), Recipient, Deferred),
            (reply(452, "4.5.3 recipient limit"), Recipient, Deferred),
            (reply(552, "Too many recipients"), Recipient, Deferred),
            (reply(552, "5.5.3 recipient limit"), Recipient, Deferred),
            // At the sender a bare 552 is about the size declared; and a
            // code of its own says what it is, which is not a quota here.
            (reply(552, "message size exceeds limit"), Sender, Protocol),
            (reply(552, "5.3.4 message too big"), Message, Protocol),
            (
                reply(552, "5.2.3 message length exceeds limit"),
                Message,
                Protocol,
            ),
            // Other final refusals, and codes without an enhanced code.
            (reply(550, "no such user"), Recipient, Protocol),
            (reply(530, "authentication required"), Sender, Rejected),
            // Temporary: try again later. 421 also ends the connection, but
            // it is an answer: the server did not take the message.
            (reply(451, "4.7.1 greylisted"), Recipient, Deferred),
            (reply(450, "4.2.1 mailbox busy"), Recipient, Deferred),
            (reply(421, "4.3.2 shutting down"), Sender, Deferred),
            (reply(421, "4.3.2 shutting down"), Message, Deferred),
            // A 4xx code with a final-looking text is still the server's
            // "not now"; a 5xx code with a 4.x.x text is still final.
            (reply(451, "5.1.1 odd"), Recipient, Deferred),
            (reply(550, "4.1.1 odd"), Recipient, Protocol),
        ];
        for (reply, stage, kind) in cases {
            assert_eq!(classify(&reply, stage), kind, "{reply} at {stage:?}");
        }
    }

    #[test]
    fn only_a_code_of_the_replys_own_class_counts() {
        let odd = reply(450, "5.2.2 mailbox full");
        assert_eq!(classify(&odd, Stage::Recipient), RemoteErrorKind::Deferred);
        let odd = reply(550, "4.7.1 odd");
        assert_eq!(classify(&odd, Stage::Recipient), RemoteErrorKind::Protocol);
    }

    #[test]
    fn a_refusal_carries_the_enhanced_status_code_it_leads_with() {
        let wrong_address = transaction_refusal(
            "the server refused the recipient",
            &reply(550, "5.1.1 no such user"),
            Stage::Recipient,
        );
        assert_eq!(wrong_address.kind, RemoteErrorKind::InvalidInput);
        assert_eq!(wrong_address.status.as_deref(), Some("5.1.1"));
        let policy = transaction_refusal("refused", &reply(554, "5.7.1 blocked"), Stage::Message);
        assert_eq!(policy.kind, RemoteErrorKind::Denied);
        assert_eq!(policy.status.as_deref(), Some("5.7.1"));
        let later = refusal("refused", &reply(451, "4.3.0 try later"));
        assert_eq!(later.status.as_deref(), Some("4.3.0"));
        // A code of another class than the reply's, and no code at all, say nothing.
        assert_eq!(refusal("refused", &reply(451, "5.1.1 odd")).status, None);
        assert_eq!(refusal("refused", &reply(554, "no code")).status, None);
    }
}
