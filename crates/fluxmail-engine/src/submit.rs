//! What the engine needs to send mail over SMTP submission (RFC 6409): the
//! host passes a [`Submitter`]; tests pass a fake one.

use std::sync::Arc;

use fluxmail_proto::{DeliverBy, DsnRequest, Endpoint, MessageId, PartId, Priority};
use serde::{Deserialize, Serialize};

use crate::{Interrupt, Login, RemoteError, RemoteErrorKind};

/// Who a message is delivered to, apart from what its headers say: the SMTP
/// envelope (RFC 5321 `MAIL FROM` and `RCPT TO`) or a JMAP submission
/// envelope (RFC 8621). Bcc recipients are here and not in the headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// The sender's address, bare (no display name, no angle brackets).
    pub from: String,
    /// Every recipient's address, bare: To, Cc and Bcc together.
    pub recipients: Vec<String>,
    /// Delivery status notifications to ask for (RFC 3461); `None` leaves
    /// them to the server's defaults.
    pub dsn: Option<DsnRequest>,
    /// Deliver over TLS all the way (REQUIRETLS, RFC 8689). Only SMTP
    /// submission carries it, and a session refuses the message, never
    /// sending it without, when the server does not offer the extension
    /// or the connection is not encrypted.
    pub require_tls: bool,
    /// The server's id of the identity that sends the message, for a server
    /// that keeps identities (JMAP); `None` leaves the server to pick one
    /// by `from`.
    pub identity: Option<String>,
    /// Have the server hold the message until this time, in Unix seconds,
    /// and release it then, with no way to take it back. SMTP carries it as
    /// `HOLDUNTIL` (RFC 4865) and a session refuses the message, never
    /// sending it at once, when the server does not offer FUTURERELEASE;
    /// Microsoft Graph carries it as a deferred send; JMAP as `HOLDUNTIL`,
    /// refused when the account's submission lists no FUTURERELEASE. A JMAP
    /// submission held for a cancelable delay takes no `hold_until`.
    pub hold_until: Option<i64>,
    /// How urgent the message is, for a submission server that offers
    /// `MT-PRIORITY` (RFC 6710): it lets the message overtake other mail in
    /// its queue. A server without the extension, and every other protocol,
    /// ignores it: the message's own header fields carry the priority.
    /// `None` is normal.
    pub priority: Option<Priority>,
    /// Have the server deliver the message within a time, or say it could
    /// not (`DELIVERBY`, RFC 2852). Only SMTP submission carries it, and a
    /// session refuses the message, never sending it without, when the
    /// server does not offer the extension or, for
    /// [`DeliverByMode::Return`](fluxmail_proto::DeliverByMode::Return), a
    /// shorter time than the server's minimum is asked. The time counts
    /// from the moment the message is handed to the server.
    pub deliver_by: Option<DeliverBy>,
    /// Stretches of the message that are the content of a part of a message
    /// the account's IMAP server already holds, so that the server can build
    /// the sent copy from its own bytes instead of receiving them again
    /// (`APPEND ... CATENATE`, RFC 4469). Sorted, and none overlaps another.
    /// Empty when nothing of the message can be taken from the server: it
    /// has no such file, or it is signed or encrypted.
    pub stored_parts: Vec<StoredPart>,
}

impl Envelope {
    /// An envelope that asks for no delivery status notifications and no
    /// REQUIRETLS.
    pub fn new(from: impl Into<String>, recipients: Vec<String>) -> Self {
        Self {
            from: from.into(),
            recipients,
            dsn: None,
            require_tls: false,
            identity: None,
            hold_until: None,
            priority: None,
            deliver_by: None,
            stored_parts: Vec::new(),
        }
    }

    /// The same envelope, sent as the server's identity `identity`.
    #[must_use]
    pub fn with_identity(mut self, identity: impl Into<String>) -> Self {
        self.identity = Some(identity.into());
        self
    }

    /// The same envelope, asking for `dsn`. A submission server that does
    /// not offer DSN refuses a message that asks for it: check
    /// [`SubmissionFeatures::dsn`] first.
    #[must_use]
    pub fn with_dsn(mut self, dsn: DsnRequest) -> Self {
        self.dsn = Some(dsn);
        self
    }

    /// The same envelope, asking for REQUIRETLS.
    #[must_use]
    pub fn with_require_tls(mut self) -> Self {
        self.require_tls = true;
        self
    }

    /// The same envelope, held by the server until `at` (Unix seconds). Check
    /// [`SubmissionFeatures::future_release`] first.
    #[must_use]
    pub fn with_hold_until(mut self, at: i64) -> Self {
        self.hold_until = Some(at);
        self
    }

    /// The same envelope, with the priority `priority` for a server that
    /// ranks its queue by it.
    #[must_use]
    pub fn with_priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// The same envelope, asking the server to deliver within `deliver_by`.
    /// Check [`SubmissionFeatures::deliver_by`] first.
    #[must_use]
    pub fn with_deliver_by(mut self, deliver_by: DeliverBy) -> Self {
        self.deliver_by = Some(deliver_by);
        self
    }
}

/// The bytes of a message that stand for one part of a message the account
/// keeps on its IMAP server: the transfer-encoded content of a file
/// attached from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPart {
    /// The message the part belongs to.
    pub message: MessageId,
    /// The part, which for an IMAP account is its section number.
    pub part: PartId,
    /// The range of the message's bytes the content takes: its start and
    /// its end (exclusive).
    pub start: usize,
    pub end: usize,
}

/// Opens logged-in sessions to SMTP submission servers.
pub trait Submitter: Send + Sync {
    /// Connects to `server` (TLS or STARTTLS as it says) and signs in. Blocks
    /// for at most the implementation's own connect and read timeouts. A
    /// submitter that cannot sign in with the kind of credential given, or
    /// with any mechanism the server offers, fails with
    /// [`RemoteErrorKind::Protocol`](crate::RemoteErrorKind::Protocol).
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn Submission>, RemoteError>;
}

/// SMTP commands that can hand the completed message to the server.
#[derive(Debug, Clone, Copy)]
pub enum SmtpTransfer {
    Data,
    Bdat,
    Burl,
}

/// What the client could observe at the final SMTP handoff.
pub enum SmtpFinalReply<R, E> {
    Accepted,
    Refused(R),
    UrlRefused(R),
    Unconfirmed(RemoteErrorKind, Result<R, E>),
}

/// Classifies a complete reply or a failure while writing the final transfer
/// or waiting for its reply. Such a failure leaves acceptance unconfirmed.
pub fn smtp_final_reply<R, E>(
    observed: Result<(u16, R), E>,
    transfer: SmtpTransfer,
) -> SmtpFinalReply<R, E> {
    match observed {
        Ok((code, reply)) => {
            if (200..300).contains(&code) {
                SmtpFinalReply::Accepted
            } else if (400..600).contains(&code) {
                match transfer {
                    SmtpTransfer::Burl if code == 554 => SmtpFinalReply::UrlRefused(reply),
                    _ => SmtpFinalReply::Refused(reply),
                }
            } else {
                SmtpFinalReply::Unconfirmed(RemoteErrorKind::Unreachable, Ok(reply))
            }
        }
        Err(error) => SmtpFinalReply::Unconfirmed(RemoteErrorKind::Unreachable, Err(error)),
    }
}

/// Whether the SMTP session's failure leaves acceptance known to be absent:
/// every one does but an unconfirmed final handoff (see [`Submission::send`]).
/// This does not override recipient checkpoints or decide when to retry.
pub(crate) fn smtp_retry_safe(kind: RemoteErrorKind) -> bool {
    !matches!(kind, RemoteErrorKind::Unreachable)
}

/// One signed-in submission connection. Calls block on the network; a call
/// that fails with [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable),
/// [`Rejected`](crate::RemoteErrorKind::Rejected) or
/// [`Deferred`](crate::RemoteErrorKind::Deferred) leaves the session
/// unusable. A failure of [`send`](Self::send) that is
/// [`Protocol`](crate::RemoteErrorKind::Protocol),
/// [`Unsupported`](crate::RemoteErrorKind::Unsupported),
/// [`InvalidInput`](crate::RemoteErrorKind::InvalidInput),
/// [`Denied`](crate::RemoteErrorKind::Denied) or
/// [`OverQuota`](crate::RemoteErrorKind::OverQuota) leaves it ready
/// for the next message.
pub trait Submission: Send {
    /// What the server accepts, as it announced after sign-in, and the limit
    /// on recipients a failed [`send`](Self::send) has shown.
    fn features(&self) -> SubmissionFeatures;

    /// Sends `message` to `envelope`'s recipients. `message` is the whole
    /// RFC 5322 text with CRLF line ends and, unless the server offers
    /// 8BITMIME (or BINARYMIME), only 7-bit bytes. The recipients are one
    /// transaction: no more than the server's
    /// [`group_len`](SubmissionFeatures::group_len) allows. The caller
    /// sends a longer list in groups, and connects again when the server's
    /// [`max_transactions`](SubmissionFeatures::max_transactions) is used up.
    ///
    /// The recipients are submitted together. A refusal names each refused
    /// recipient, and the server takes no responsibility for the transaction.
    /// The kind says what the server answered:
    /// [`InvalidInput`](crate::RemoteErrorKind::InvalidInput) for an
    /// address it found wrong, [`Unsupported`](crate::RemoteErrorKind::Unsupported)
    /// for an envelope that asks for what the server or the connection
    /// cannot do, [`Rejected`](crate::RemoteErrorKind::Rejected) for a
    /// sender or recipient it will not serve this login, [`Deferred`](crate::RemoteErrorKind::Deferred)
    /// for a temporary refusal, [`Protocol`](crate::RemoteErrorKind::Protocol)
    /// for any other final one. All of these mean the server did not take
    /// the message, so sending it again is safe once the cause is gone. A
    /// connection lost before the server had the whole message is
    /// [`Deferred`](crate::RemoteErrorKind::Deferred) too, and so is a 421
    /// at any step: the server drops what it did not take.
    /// [`Unreachable`](crate::RemoteErrorKind::Unreachable) is an unconfirmed
    /// final handoff alone: the whole message went out and no complete reply
    /// came back. The caller must preserve its in-flight checkpoint, since
    /// the server may have taken the message.
    /// A successful call confirms the server's positive reply to the handoff.
    ///
    /// A server can take the first recipients and refuse all the others for
    /// their number alone (452, RFC 5321 section 4.5.3.1.10) without having
    /// announced a limit. The call fails with
    /// [`Deferred`](crate::RemoteErrorKind::Deferred), nothing was sent, and
    /// from then on this session's [`features`](Self::features) give the
    /// number it took as
    /// [`max_recipients`](SubmissionFeatures::max_recipients): the caller
    /// connects again and sends groups of that size.
    ///
    /// [`OverQuota`](crate::RemoteErrorKind::OverQuota) is a server whose
    /// storage is full, and [`Denied`](crate::RemoteErrorKind::Denied) one
    /// whose policy forbids this sender or message. A message over the
    /// server's size limit is refused before any of it is sent.
    fn send(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError>;

    /// Sends the message that the IMAP URL `url` names to `envelope`'s
    /// recipients, without sending any of it: the server fetches it itself
    /// (`BURL`, RFC 4468). `url` is an authorized URL as
    /// [`MailSession::authorize_urls`](crate::MailSession::authorize_urls)
    /// makes it with [`UrlAccess::Submit`](crate::UrlAccess::Submit).
    /// `message` is the message the URL names, as the caller has it: the
    /// session reads its size and its character set from it, and sends none
    /// of it. Check [`SubmissionFeatures::burl_imap`] first.
    ///
    /// Fails like [`send`](Self::send), and with
    /// [`RemoteErrorKind::Unsupported`] when the server does not take the
    /// URL (it cannot fetch it, does not trust the IMAP server, or does not
    /// offer BURL): nothing was delivered, and [`send`](Self::send) with the
    /// message itself may still work.
    fn send_url(
        &mut self,
        _envelope: &Envelope,
        _url: &str,
        _message: &[u8],
    ) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "the session cannot have the server fetch a message from a URL",
        ))
    }

    /// Ends the session from another thread: a call blocked on the network,
    /// and every later one, fails at once as for a lost connection (see
    /// [`send`](Self::send)).
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;

    /// Ends the session politely. Later calls to [`send`](Self::send) fail.
    fn quit(&mut self);
}

/// Extensions of a submission session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubmissionFeatures {
    /// The largest message the server takes, in bytes (RFC 1870); `None`
    /// when it states no limit.
    pub max_size: Option<u64>,
    /// 8BITMIME (RFC 6152): the message may hold 8-bit bytes.
    pub eight_bit_mime: bool,
    /// SMTPUTF8 (RFC 6531): addresses may hold non-ASCII characters.
    pub smtp_utf8: bool,
    /// DSN (RFC 3461): the envelope may carry a [`DsnRequest`].
    pub dsn: bool,
    /// REQUIRETLS (RFC 8689): the server takes a message that must travel
    /// over TLS all the way, and the connection is encrypted.
    pub require_tls: bool,
    /// CHUNKING (RFC 3030): the message goes in `BDAT` chunks, with no
    /// dot-stuffing.
    pub chunking: bool,
    /// PIPELINING (RFC 2920): the envelope goes out in one round trip.
    pub pipelining: bool,
    /// FUTURERELEASE (RFC 4865): how far ahead the server holds a message
    /// for later release; `None` when it does not offer the extension.
    pub future_release: Option<FutureRelease>,
    /// BINARYMIME (RFC 3030): the message may hold any bytes, NUL and
    /// over-long lines included. It goes in `BDAT` chunks.
    pub binary_mime: bool,
    /// MT-PRIORITY (RFC 6710): the server ranks its queue by
    /// [`Envelope::priority`].
    pub priority: bool,
    /// DELIVERBY (RFC 2852): the shortest deadline in seconds the server
    /// accepts, `Some(0)` for no minimum; `None` when it does not offer the
    /// extension.
    pub deliver_by: Option<u32>,
    /// ENHANCEDSTATUSCODES (RFC 2034): the server's replies lead with an
    /// enhanced status code.
    pub enhanced_status_codes: bool,
    /// The most recipients in one transaction: LIMITS `RCPTMAX` (RFC 9422),
    /// or how many the server took before it refused more (see
    /// [`Submission::send`]); `None` when neither is known. See
    /// [`group_len`](Self::group_len).
    pub max_recipients: Option<u32>,
    /// LIMITS `MAILMAX` (RFC 9422): the most transactions in one session;
    /// `None` when the server states no limit. A client that has reached it
    /// connects again.
    pub max_transactions: Option<u32>,
    /// LIMITS `RCPTDOMAINMAX` (RFC 9422): the most distinct recipient
    /// domains in one transaction; `None` when the server states no limit.
    pub max_recipient_domains: Option<u32>,
    /// BURL with `imap` (RFC 4468): [`Submission::send_url`] has the server
    /// fetch a message from an IMAP URL.
    pub burl_imap: bool,
}

impl SubmissionFeatures {
    /// How many of the leading `recipients` fit in one transaction under the
    /// server's `RCPTMAX` and `RCPTDOMAINMAX`. Without limits that is all of
    /// them; a list that is not empty yields at least one.
    #[must_use]
    pub fn group_len(&self, recipients: &[String]) -> usize {
        let at_most = |limit: Option<u32>| {
            limit.map_or(usize::MAX, |n| {
                usize::try_from(n).unwrap_or(usize::MAX).max(1)
            })
        };
        let (max_recipients, max_domains) = (
            at_most(self.max_recipients),
            at_most(self.max_recipient_domains),
        );
        let counting_domains = self.max_recipient_domains.is_some();
        let mut domains: Vec<&str> = Vec::new();
        let mut taken = 0;
        for address in recipients {
            let domain = address.rsplit_once('@').map_or("", |(_, domain)| domain);
            let new_domain =
                counting_domains && !domains.iter().any(|seen| seen.eq_ignore_ascii_case(domain));
            if taken == max_recipients || (new_domain && domains.len() == max_domains) {
                break;
            }
            if new_domain {
                domains.push(domain);
            }
            taken += 1;
        }
        taken
    }
}

/// What a server advertises of FUTURERELEASE (RFC 4865 section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FutureRelease {
    /// The longest wait it holds a message for, in seconds.
    pub max_interval: u32,
    /// The latest release time it accepts, in Unix seconds.
    pub max_until: i64,
}

impl FutureRelease {
    /// Whether the server holds a message released at `at` (Unix seconds)
    /// when it is submitted at `now`.
    #[must_use]
    pub fn allows(&self, now: i64, at: i64) -> bool {
        release_allowed(now, at, self.max_interval, self.max_until)
    }
}

// Both RFC 4865 limits are inclusive. Keep the decision independent of the
// submission session so the extracted contract covers the entire time range.
fn release_allowed(now: i64, at: i64, max_interval: u32, max_until: i64) -> bool {
    at > now && at.saturating_sub(now) <= i64::from(max_interval) && at <= max_until
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(addresses: &[&str]) -> Vec<String> {
        addresses
            .iter()
            .map(|address| (*address).to_owned())
            .collect()
    }

    #[test]
    fn no_limits_take_every_recipient_in_one_group() {
        let to = list(&["a@x.org", "b@y.org", "c@z.org"]);
        assert_eq!(SubmissionFeatures::default().group_len(&to), 3);
        assert_eq!(SubmissionFeatures::default().group_len(&[]), 0);
    }

    #[test]
    fn a_recipient_count_limit_cuts_the_group() {
        let features = SubmissionFeatures {
            max_recipients: Some(2),
            ..SubmissionFeatures::default()
        };
        assert_eq!(
            features.group_len(&list(&["a@x.org", "b@x.org", "c@x.org"])),
            2
        );
        assert_eq!(features.group_len(&list(&["a@x.org"])), 1);
        // A limit of zero would never send: the group is still one.
        let none = SubmissionFeatures {
            max_recipients: Some(0),
            ..SubmissionFeatures::default()
        };
        assert_eq!(none.group_len(&list(&["a@x.org", "b@x.org"])), 1);
    }

    #[test]
    fn a_domain_limit_counts_each_domain_once_whatever_its_case() {
        let features = SubmissionFeatures {
            max_recipient_domains: Some(2),
            ..SubmissionFeatures::default()
        };
        let to = list(&["a@x.org", "b@X.ORG", "c@y.org", "d@x.org", "e@z.org"]);
        // Two domains fill the group; a third recipient of either joins it,
        // but another domain ends it.
        assert_eq!(features.group_len(&to), 4);
        assert_eq!(features.group_len(&list(&["e@z.org"])), 1);
    }

    #[test]
    fn both_limits_apply_together() {
        let features = SubmissionFeatures {
            max_recipients: Some(3),
            max_recipient_domains: Some(1),
            ..SubmissionFeatures::default()
        };
        assert_eq!(
            features.group_len(&list(&["a@x.org", "b@x.org", "c@y.org"])),
            2
        );
        assert_eq!(
            features.group_len(&list(&["a@x.org", "b@x.org", "c@x.org", "d@x.org"])),
            3
        );
    }
}
