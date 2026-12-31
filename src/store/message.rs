//! What the store tells people when a request fails: sentences for the screen,
//! not the engine's log lines.
//!
//! A [`Message`] is the structured reason, not its text: the page translates
//! it inside a closure ([`Message::text`]), so a message that stays on screen
//! follows a change of language.

use fluxmail_proto::{
    AddressError, Auth, BlindCopyState, Failure, FailureKind, OutboxItem, OutboxKind, OutboxState,
    UnsubscribeError,
};
use nsh_core::prelude::SharedString;

use super::CertificateCheck;

/// Why a request failed, in what the screen needs to word it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Message {
    /// A command sent before the backend opened.
    NotReady,
    /// The address the person typed is not one.
    Address(AddressError),
    Conflict,
    NotFound,
    MailOperation,
    Unsubscribe(UnsubscribeError),
    /// The passphrase does not open the backup's secret keys.
    WrongPassphrase,
    InvalidMaildirFolder(String),
    Label(&'static str),
    Server(SharedString),
    RateLimited,
    /// Another mailbox cannot be opened while this many unsent messages and
    /// queued changes are for the one open now.
    MailboxInUse(u32),
    /// The account's password is refused by its mail server or missing.
    Unauthenticated,
    /// The server says the account may not do this.
    Denied(String),
    /// The server's storage or sending limit is reached.
    OverQuota(String),
    /// The server's certificate is not trusted: what to look at to decide.
    Certificate(Box<CertificateCheck>),
    GoogleBrowser,
    GoogleSignIn(String),
    /// The engine's own sentence. The engine words its messages in English
    /// and they cross the protocol as text, so this one is shown as it is
    /// (made a sentence by [`sentence`]), not translated.
    Invalid(String),
    /// The engine's detail, which is English text as well.
    Unavailable(String),
    Internal(String),
}

impl Message {
    /// The locale key of the text; every key is in each `locales/` file.
    fn key(&self) -> &'static str {
        match self {
            Self::NotReady => "errors.not_ready",
            Self::Address(AddressError::Empty) => "errors.address.empty",
            Self::Address(AddressError::Whitespace) => "errors.address.whitespace",
            Self::Address(AddressError::TooLong) => "errors.address.too_long",
            Self::Address(AddressError::At) => "errors.address.at",
            Self::Address(AddressError::EmptyLocalPart) => "errors.address.empty_local_part",
            Self::Address(AddressError::InvalidDomain) => "errors.address.invalid_domain",
            Self::Conflict => "errors.failure.conflict",
            Self::NotFound => "errors.failure.not_found",
            Self::MailOperation => "errors.mail.operation",
            Self::Unsubscribe(reason) => match reason {
                UnsubscribeError::Blocked => "mail.reader.unsubscribe.blocked",
                UnsubscribeError::Resolution => "mail.reader.unsubscribe.resolution",
                UnsubscribeError::Unreachable => "mail.reader.unsubscribe.unreachable",
                UnsubscribeError::Rejected => "mail.reader.unsubscribe.rejected",
                UnsubscribeError::Verification => "mail.reader.unsubscribe.verification",
                UnsubscribeError::Changed => "mail.reader.unsubscribe.changed",
            },
            Self::WrongPassphrase => "errors.failure.wrong_passphrase",
            Self::InvalidMaildirFolder(_) => "data.import.check.folder_name",
            Self::Label(key) => key,
            Self::Server(_) => "errors.failure.invalid",
            Self::RateLimited => "errors.failure.rate_limited",
            Self::MailboxInUse(1) => "accounts.mailboxes.in_use_one",
            Self::MailboxInUse(_) => "accounts.mailboxes.in_use_many",
            Self::Unauthenticated => "errors.failure.unauthenticated",
            Self::Denied(_) => "errors.failure.denied",
            Self::OverQuota(_) => "errors.failure.over_quota",
            Self::Certificate(_) => "network.certificate_refused",
            Self::GoogleBrowser => "accounts.form.google_browser",
            Self::GoogleSignIn(_) => "accounts.form.google_failed",
            Self::Invalid(_) => "errors.failure.invalid",
            Self::Unavailable(_) => "errors.failure.unavailable",
            Self::Internal(_) => "errors.failure.internal",
        }
    }

    /// What the key's `%{detail}` stands for.
    fn detail(&self) -> Option<&str> {
        match self {
            Self::Server(detail) => Some(detail.as_ref()),
            Self::InvalidMaildirFolder(detail)
            | Self::Invalid(detail)
            | Self::Unavailable(detail)
            | Self::Internal(detail)
            | Self::Denied(detail)
            | Self::OverQuota(detail)
            | Self::GoogleSignIn(detail) => Some(detail),
            _ => None,
        }
    }

    /// The message for credentials the person just gave: a refusal is about
    /// them, not about ones the account has lost.
    pub(crate) fn refused(self, auth: &Auth) -> Self {
        match (self, auth) {
            (Self::Unauthenticated, Auth::Password) => Self::Label("accounts.server.refused"),
            (Self::Unauthenticated, Auth::Token) => Self::Label("accounts.server.token_refused"),
            (Self::Unauthenticated, Auth::OAuth2(_)) => Self::Label("accounts.auth.denied"),
            (message, _) => message,
        }
    }

    /// The text in the language shown. Reading it inside a closure follows a
    /// change of language.
    pub(crate) fn text(&self) -> String {
        if let Self::MailboxInUse(waiting) = self {
            return nsh_core::t!(self.key(), count = *waiting);
        }
        match self.detail() {
            Some(detail) => nsh_core::t!(self.key(), detail = detail),
            None => nsh_core::t!(self.key()),
        }
    }
}

/// The locale key that says what of a failed outbox entry has failed. A
/// message the server has or may have taken is never called unsent: the
/// person would write it again.
pub(crate) fn outbox_failure(item: &OutboxItem) -> &'static str {
    if item.kind == OutboxKind::SaveDraft {
        "compose.outbox.save_failed"
    } else if !item.accepted
        && (item.undo.is_some_and(|undo| undo.on_server)
            || item
                .scheduled
                .is_some_and(|scheduled| scheduled.on_server && scheduled.cancelable))
    {
        if item.undo.is_some_and(|undo| undo.cancellation_requested)
            || item
                .scheduled
                .is_some_and(|scheduled| scheduled.cancellation_requested)
        {
            "compose.undo.pending"
        } else {
            "compose.undo.held"
        }
    } else if !item.accepted {
        match &item.state {
            OutboxState::Failed(failure) if failure.kind == FailureKind::Unconfirmed => {
                "compose.outbox.unconfirmed"
            }
            _ => "compose.outbox.send_failed",
        }
    } else if item.partial {
        "compose.outbox.partly_sent"
    } else if item.undelivered.is_empty() {
        "compose.outbox.filing_failed"
    } else if item
        .undelivered
        .iter()
        .all(|copy| copy.state == BlindCopyState::Waiting)
    {
        "compose.outbox.bcc_pending"
    } else {
        "compose.outbox.bcc_missing"
    }
}

/// Why an outbox entry failed. Its conflicts are a server's refusal or what
/// the engine could not finish, not an account that exists already: they
/// carry their own reason.
pub(crate) fn outbox_reason(entry: &Failure) -> Message {
    match entry.kind {
        FailureKind::Conflict => Message::Invalid(sentence(&entry.message)),
        _ => failure(entry),
    }
}

pub(crate) fn failure(failure: &Failure) -> Message {
    match failure.kind {
        FailureKind::Conflict => Message::Conflict,
        FailureKind::TransferProtected => Message::Label("mail.move.protection.copy"),
        FailureKind::CopyPending => Message::Label("mail.move.protection.pending"),
        FailureKind::Unconfirmed => Message::Label("compose.outbox.may_have_sent"),
        FailureKind::NotFound => Message::NotFound,
        FailureKind::Unauthenticated => Message::Unauthenticated,
        FailureKind::PermissionDenied => Message::Denied(failure.message.clone()),
        FailureKind::QuotaExceeded => Message::OverQuota(failure.message.clone()),
        FailureKind::RateLimited => Message::RateLimited,
        FailureKind::InvalidInput => Message::Invalid(sentence(&failure.message)),
        FailureKind::Unavailable | FailureKind::Unsupported => {
            Message::Unavailable(failure.message.clone())
        }
        FailureKind::UntrustedCertificate => {
            Message::Certificate(Box::new(CertificateCheck::refused(&failure.message)))
        }
        FailureKind::Unsubscribe(reason) => Message::Unsubscribe(reason),
        FailureKind::WrongPassphrase => Message::WrongPassphrase,
        FailureKind::Internal => Message::Internal(failure.message.clone()),
        FailureKind::CodeExpired => Message::Label("accounts.device.expired"),
        FailureKind::WrongAddress => Message::Label("accounts.auth.wrong_address"),
        FailureKind::MailboxUnavailable => Message::Label("accounts.mailboxes.unavailable"),
        FailureKind::DownloadsHeld => Message::Label("errors.failure.downloads_held"),
        FailureKind::MailboxInUse { waiting } => Message::MailboxInUse(waiting),
    }
}

/// The engine words its messages as lowercase fragments; the screen shows a
/// sentence.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut text: String = first.to_uppercase().chain(chars).collect();
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn engine_fragments_become_sentences() {
        assert_eq!(
            sentence("the display name is longer than 128 characters"),
            "The display name is longer than 128 characters."
        );
        assert_eq!(sentence("Already a sentence."), "Already a sentence.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn a_protected_transfer_suggests_a_copy_instead_of_retrying() {
        let problem = Failure::new(FailureKind::TransferProtected, "private note");
        assert_eq!(
            failure(&problem),
            Message::Label("mail.move.protection.copy")
        );
        let problem = Failure::new(FailureKind::CopyPending, "provisional copy");
        assert_eq!(
            failure(&problem),
            Message::Label("mail.move.protection.pending")
        );
    }

    #[test]
    fn a_duplicate_reads_as_already_added() {
        let conflict = Failure::new(
            FailureKind::Conflict,
            "an account for a@b.co already exists",
        );
        assert_eq!(failure(&conflict), Message::Conflict);
    }

    #[test]
    fn a_refused_outbox_entry_carries_the_servers_reason() {
        let refused = Failure::new(FailureKind::Conflict, "554 message rejected");
        assert_eq!(
            outbox_reason(&refused),
            Message::Invalid("554 message rejected.".to_owned())
        );
    }

    #[test]
    fn an_invalid_input_carries_the_engines_sentence() {
        let invalid = Failure::new(FailureKind::InvalidInput, "the name is too long");
        assert_eq!(
            failure(&invalid),
            Message::Invalid("The name is too long.".to_owned())
        );
    }

    #[test]
    fn storage_and_internal_failures_carry_the_engines_detail() {
        let unavailable = Failure::new(FailureKind::Unavailable, "disk is full");
        assert_eq!(
            failure(&unavailable),
            Message::Unavailable("disk is full".to_owned())
        );
        let internal = Failure::new(FailureKind::Internal, "lock poisoned");
        assert_eq!(
            failure(&internal),
            Message::Internal("lock poisoned".to_owned())
        );
    }

    #[test]
    fn an_unsubscribe_link_that_could_not_be_checked_can_be_tried_again() {
        let message = Message::Unsubscribe(UnsubscribeError::Verification);
        for (json, retry) in [
            (include_str!("../../locales/en.json"), "try again"),
            (include_str!("../../locales/zh.json"), "重试"),
        ] {
            let texts: HashMap<String, String> = serde_json::from_str(json).unwrap();
            let text = &texts[message.key()];
            assert!(text.contains(retry), "{text}");
        }
    }

    /// Every message has a text in each language, and the ones with a detail
    /// say where it goes.
    #[test]
    fn every_message_has_a_text_in_each_language() {
        let messages = [
            Message::NotReady,
            Message::Address(AddressError::Empty),
            Message::Address(AddressError::Whitespace),
            Message::Address(AddressError::TooLong),
            Message::Address(AddressError::At),
            Message::Address(AddressError::EmptyLocalPart),
            Message::Address(AddressError::InvalidDomain),
            Message::Conflict,
            Message::Unauthenticated,
            Message::GoogleBrowser,
            Message::GoogleSignIn(String::new()),
            Message::NotFound,
            Message::MailOperation,
            Message::WrongPassphrase,
            Message::RateLimited,
            Message::MailboxInUse(1),
            Message::MailboxInUse(2),
            Message::Label("accounts.device.expired"),
            Message::Label("accounts.auth.wrong_address"),
            Message::Label("accounts.mailboxes.unavailable"),
            Message::Label("errors.failure.downloads_held"),
            Message::Certificate(Box::default()),
            Message::Server("text from the server".into()),
            Message::Label("accounts.server.changed"),
            Message::Label("accounts.server.submission_pending"),
            Message::Label("compose.outbox.gone"),
            Message::Label("compose.outbox.may_have_sent"),
            Message::Label("mailbox.manage.name_taken"),
            Message::Label("mailbox.manage.rename_conflict"),
            Message::Unauthenticated.refused(&Auth::Password),
            Message::Unauthenticated.refused(&Auth::Token),
            Message::Unauthenticated
                .refused(&Auth::OAuth2(fluxmail_proto::OAuthProvider::Microsoft)),
            Message::Invalid(String::new()),
            Message::Unavailable(String::new()),
            Message::Internal(String::new()),
        ];
        for (tag, json) in [
            ("en", include_str!("../../locales/en.json")),
            ("zh", include_str!("../../locales/zh.json")),
        ] {
            let texts: HashMap<String, String> = serde_json::from_str(json).unwrap();
            for message in &messages {
                let text = texts
                    .get(message.key())
                    .unwrap_or_else(|| panic!("{tag}: no text for {}", message.key()));
                assert_eq!(
                    text.contains("%{detail}"),
                    message.detail().is_some(),
                    "{tag}: {}",
                    message.key()
                );
            }
        }
    }
}
