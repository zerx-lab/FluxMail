//! What the engine needs to send mail over SMTP submission (RFC 6409): the
//! host passes a [`Submitter`]; tests pass a fake one.

use std::sync::Arc;

use fluxmail_proto::Endpoint;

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
}

impl Envelope {
    /// An envelope that asks for no delivery status notifications.
    pub fn new(from: impl Into<String>, recipients: Vec<String>) -> Self {
        Self {
            from: from.into(),
            recipients,
            dsn: None,
        }
    }

    /// The same envelope, asking for `dsn`.
    #[must_use]
    pub fn with_dsn(mut self, dsn: DsnRequest) -> Self {
        self.dsn = Some(dsn);
        self
    }
}

/// What a sender asks the servers on the way to report about delivery
/// (RFC 3461). A submission server that does not offer DSN refuses a
/// message that asks for it: check [`SubmissionFeatures::dsn`] first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsnRequest {
    /// Which outcomes to be told about, for every recipient.
    pub notify: DsnNotify,
    /// How much of the message a failure report carries; `None` leaves it
    /// to the server.
    pub ret: Option<DsnReturn>,
    /// An identifier the reports quote back, to match them to the message.
    pub envelope_id: Option<String>,
}

/// The `NOTIFY` choice of a [`DsnRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DsnNotify {
    /// No report at all, not even for a failure.
    Never,
    /// Report the outcomes set here. With none set, the choice is left to
    /// the server (which reports failures and delays).
    On {
        success: bool,
        failure: bool,
        delay: bool,
    },
}

/// The `RET` choice of a [`DsnRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DsnReturn {
    /// A failure report returns the whole message.
    Full,
    /// A failure report returns the headers only.
    Headers,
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
/// that fails with [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable)
/// or [`RemoteErrorKind::Rejected`](crate::RemoteErrorKind::Rejected) leaves
/// the session unusable. A [`RemoteErrorKind::Protocol`](crate::RemoteErrorKind::Protocol)
/// failure of [`send`](Self::send) leaves it ready for the next message.
pub trait Submission: Send {
    /// What the server accepts, as it announced after sign-in.
    fn features(&self) -> SubmissionFeatures;

    /// Sends `message` to `envelope`'s recipients. `message` is the whole
    /// RFC 5322 text with CRLF line ends and, unless the server offers
    /// 8BITMIME, only 7-bit bytes.
    ///
    /// Either every recipient takes the message or none does: a refused
    /// recipient fails the call with [`RemoteErrorKind::Protocol`](crate::RemoteErrorKind::Protocol)
    /// (or [`Unreachable`](crate::RemoteErrorKind::Unreachable) when every
    /// refusal is temporary), naming each of them, and nothing is
    /// delivered. A message over the server's size limit fails the same way
    /// before any of it is sent.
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
    /// CHUNKING (RFC 3030): the message goes in a `BDAT` chunk, with no
    /// dot-stuffing.
    pub chunking: bool,
    /// PIPELINING (RFC 2920): the envelope goes out in one round trip.
    pub pipelining: bool,
}
