//! What the engine needs to judge who sent a message and to sign what it
//! sends: DKIM (RFC 6376), ARC (RFC 8617), `Authentication-Results`
//! (RFC 8601), DMARC (RFC 7489) and BIMI. The host passes a [`MailAuth`]; tests
//! pass a fake one.
//!
//! Every check that needs the network (DNS, HTTPS) lives behind this trait,
//! so the engine itself stays free of sockets.

use fluxmail_proto::{
    DkimAlgorithm, DkimKeySource, DkimPublication, MessageAuthentication, ReportedAuthentication,
    SenderLogo,
};

use crate::RemoteError;

/// A DKIM signing key as the engine keeps it in the secret store and hands
/// it back for signing.
#[derive(Clone, Copy)]
pub struct DkimSigner<'a> {
    /// The signing domain (`d=`).
    pub domain: &'a str,
    pub selector: &'a str,
    pub algorithm: DkimAlgorithm,
    /// The private key as PKCS #8, PEM-encoded (a `PRIVATE KEY` block).
    pub private_key: &'a str,
}

/// A signing key made or read by [`MailAuth::create_dkim_key`].
#[derive(Clone, PartialEq, Eq)]
pub struct NewDkimKey {
    pub algorithm: DkimAlgorithm,
    /// The private key as PKCS #8, PEM-encoded (a `PRIVATE KEY` block).
    pub private_key: String,
    /// The TXT record text that publishes the public key, such as
    /// `v=DKIM1; k=ed25519; p=...`.
    pub record: String,
}

/// Verifies received mail and signs outgoing mail. Calls may block on DNS
/// and HTTPS and on CPU-bound key work; the engine makes them off UI
/// threads.
pub trait MailAuth: Send + Sync {
    /// Checks the message: every DKIM signature, the ARC chain, the
    /// trusted `Authentication-Results` and DMARC. `receiving` names the
    /// hosts of the account's own mail infrastructure (its IMAP, POP3 or
    /// JMAP host, the provider's domains): an `Authentication-Results`
    /// field counts only when its `authserv-id` belongs to them and the
    /// receiving server wrote it.
    ///
    /// `arrived_at` is when the account's server took the message in, as
    /// the server itself says (seconds since the Unix epoch). A signature
    /// is judged as of the time those hosts wrote into the message, else
    /// as of `arrived_at`, else as of now.
    ///
    /// A lookup that fails shows up as a `TempError` result of the check
    /// that needed it, never as a failure of the call.
    fn authenticate(
        &self,
        raw: &[u8],
        receiving: &[String],
        arrived_at: Option<i64>,
    ) -> MessageAuthentication;

    /// The trusted `Authentication-Results` of the message and nothing
    /// else: no DNS lookup, no signature check. `receiving` is as for
    /// [`authenticate`](Self::authenticate). The junk filter reads it for
    /// every message that arrives.
    fn reported_authentication(
        &self,
        raw: &[u8],
        receiving: &[String],
    ) -> Vec<ReportedAuthentication>;

    /// The brand logo (BIMI) the message's author domain earned, judged
    /// from the message and its `authentication`. `Ok(None)`: the domain
    /// earned none (and why is the host's to log). An error is a lookup or
    /// download that may succeed later.
    fn sender_logo(
        &self,
        raw: &[u8],
        authentication: &MessageAuthentication,
    ) -> Result<Option<SenderLogo>, RemoteError>;

    /// Makes or reads a DKIM signing key.
    fn create_dkim_key(&self, source: &DkimKeySource) -> Result<NewDkimKey, MailAuthError>;

    /// Returns `raw` with a `DKIM-Signature` header field added on top.
    /// `raw` is a complete message with CRLF line ends.
    fn dkim_sign(&self, raw: &[u8], signer: &DkimSigner<'_>) -> Result<Vec<u8>, MailAuthError>;

    /// What DNS holds at `name` (without a trailing dot), compared with
    /// `record`, the TXT record [`create_dkim_key`](Self::create_dkim_key)
    /// made for it. An error is a lookup that got no answer.
    fn dkim_publication(&self, name: &str, record: &str) -> Result<DkimPublication, RemoteError>;
}

/// Why a signing key could not be made or used.
#[derive(Debug, thiserror::Error)]
pub enum MailAuthError {
    /// The key or the message is not usable for signing.
    #[error("{0}")]
    Invalid(String),
    /// The operation failed for a reason of its own.
    #[error("{0}")]
    Failed(String),
}
