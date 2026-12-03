//! What the engine needs to send mail over SMTP submission (RFC 6409): the
//! host passes a [`Submitter`]; tests pass a fake one.

use std::sync::Arc;

use fluxmail_proto::{DsnRequest, Endpoint, Priority};

use crate::{Interrupt, Login, RemoteError};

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
    /// What the server accepts, as it announced after sign-in.
    fn features(&self) -> SubmissionFeatures;

    /// Sends `message` to `envelope`'s recipients. `message` is the whole
    /// RFC 5322 text with CRLF line ends and, unless the server offers
    /// 8BITMIME (or BINARYMIME), only 7-bit bytes. The recipients are one
    /// transaction: no more than the server's
    /// [`group_len`](SubmissionFeatures::group_len) allows. The caller
    /// sends a longer list in groups, and connects again when the server's
    /// [`max_transactions`](SubmissionFeatures::max_transactions) is used up.
    ///
    /// Either every recipient takes the message or none does. A refusal
    /// fails the call, naming each refused recipient, and nothing is
    /// delivered. The kind says what the server answered:
    /// [`InvalidInput`](crate::RemoteErrorKind::InvalidInput) for an
    /// address it found wrong, [`Unsupported`](crate::RemoteErrorKind::Unsupported)
    /// for an envelope that asks for what the server or the connection
    /// cannot do, [`Rejected`](crate::RemoteErrorKind::Rejected) for a
    /// sender or recipient it will not serve this login, [`Deferred`](crate::RemoteErrorKind::Deferred)
    /// for a temporary refusal, [`Protocol`](crate::RemoteErrorKind::Protocol)
    /// for any other final one. All of these mean the server did not take
    /// the message, so sending it again is safe once the cause is gone.
    /// [`Unreachable`](crate::RemoteErrorKind::Unreachable) means the
    /// connection was lost: whether the message arrived is unknown.
    /// [`OverQuota`](crate::RemoteErrorKind::OverQuota) is a server whose
    /// storage is full, and [`Denied`](crate::RemoteErrorKind::Denied) one
    /// whose policy forbids this sender or message. A message over the
    /// server's size limit is refused before any of it is sent.
    fn send(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError>;

    /// Ends the session from another thread: a call blocked on the network,
    /// and every later one, fails with
    /// [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable) at once.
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
    /// LIMITS `RCPTMAX` (RFC 9422): the most recipients in one transaction;
    /// `None` when the server states no limit. See [`group_len`](Self::group_len).
    pub max_recipients: Option<u32>,
    /// LIMITS `MAILMAX` (RFC 9422): the most transactions in one session;
    /// `None` when the server states no limit. A client that has reached it
    /// connects again.
    pub max_transactions: Option<u32>,
    /// LIMITS `RCPTDOMAINMAX` (RFC 9422): the most distinct recipient
    /// domains in one transaction; `None` when the server states no limit.
    pub max_recipient_domains: Option<u32>,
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
        at > now && at.saturating_sub(now) <= i64::from(self.max_interval) && at <= self.max_until
    }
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
