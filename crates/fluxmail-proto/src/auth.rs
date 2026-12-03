//! Message authentication (DKIM, ARC, SPF as the receiving server reports
//! it, DMARC), the sender logo (BIMI) and DKIM signing keys.

use serde::{Deserialize, Serialize};

use crate::{Bytes, IdentityId};

/// The outcome of one authentication check, named like the results of an
/// `Authentication-Results` header field (RFC 8601).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthVerdict {
    /// Nothing to check: no signature, no policy.
    None,
    Pass,
    Fail,
    /// The check ran but its outcome carries no weight (an algorithm or a
    /// key size that is no longer accepted).
    Neutral,
    /// A lookup failed in a way that may pass on a later try.
    TempError,
    /// The signature, the key or the policy is malformed.
    PermError,
}

/// One `DKIM-Signature` header field of a message and what checking it
/// found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DkimSignatureResult {
    /// The signing domain (`d=`).
    pub domain: String,
    pub selector: String,
    /// The signing identity (`i=`), when the signature names one.
    pub identity: Option<String>,
    /// The signature's `a=` value, such as `rsa-sha256` or `ed25519-sha256`.
    pub algorithm: String,
    pub result: AuthVerdict,
    /// Why the result is not a pass.
    pub reason: Option<String>,
    /// The header field names the signature covers (`h=`), lowercase, once
    /// each. A name signed more often than the message has fields of it
    /// guards against later additions.
    pub signed_headers: Vec<String>,
    /// The signature covers only the first `l=` octets of the body.
    pub body_length_limited: bool,
}

/// What validating the message's ARC chain (RFC 8617) found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArcResult {
    /// `None` without ARC sets; `Pass` or `Fail` for a chain; `TempError`
    /// when a sealer's key could not be looked up.
    pub result: AuthVerdict,
    /// How many ARC sets the message carries.
    pub instances: u32,
    /// The instance at which validation failed.
    pub failed_instance: Option<u32>,
    pub reason: Option<String>,
    /// The sealing domain (`d=`) of each set, oldest first.
    pub sealers: Vec<String>,
}

/// An SPF result (RFC 7208).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpfVerdict {
    None,
    Pass,
    Fail,
    SoftFail,
    Neutral,
    TempError,
    PermError,
}

/// The SPF result the receiving server reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpfReport {
    pub result: SpfVerdict,
    /// The domain of the envelope sender (`smtp.mailfrom`), or the HELO
    /// name (`smtp.helo`) when no sender was reported.
    pub domain: Option<String>,
}

/// One DKIM result the receiving server reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedDkim {
    pub result: AuthVerdict,
    /// The signing domain (`header.d`), or the domain of `header.i`.
    pub domain: Option<String>,
    pub selector: Option<String>,
}

/// What one trusted `Authentication-Results` header field (RFC 8601) of the
/// account's own receiving server says. A field is trusted only when its
/// `authserv-id` belongs to the account's mail infrastructure and the
/// receiving server wrote it (see the engine's documentation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedAuthentication {
    pub authserv_id: String,
    pub spf: Option<SpfReport>,
    pub dkim: Vec<ReportedDkim>,
    /// The server's own DMARC verdict.
    pub dmarc: Option<AuthVerdict>,
}

/// What a DMARC record (RFC 7489) asks receivers to do with mail that does
/// not align.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmarcPolicy {
    None,
    Quarantine,
    Reject,
}

/// How closely an authenticated domain must match the `From` domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmarcAlignment {
    /// Same organizational domain.
    Relaxed,
    /// Same domain.
    Strict,
}

/// The DMARC evaluation of a message, made here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmarcResult {
    /// `None`: the `From` domain publishes no policy (or the message has no
    /// single `From` domain); `Pass`: a DKIM signature or the receiving
    /// server's SPF result aligns with it.
    pub result: AuthVerdict,
    pub reason: Option<String>,
    /// The `From` domain (the author domain).
    pub from_domain: Option<String>,
    /// The domain whose DMARC record applies: the author domain or its
    /// organizational domain.
    pub record_domain: Option<String>,
    /// The record's `p=`.
    pub policy: Option<DmarcPolicy>,
    /// The record's `sp=`, when it has one.
    pub subdomain_policy: Option<DmarcPolicy>,
    /// The record's `pct=`, when it has one.
    pub percent: Option<u8>,
    pub dkim_alignment: DmarcAlignment,
    pub spf_alignment: DmarcAlignment,
    /// A passing DKIM signature of an aligned domain exists.
    pub dkim_aligned: bool,
    /// The receiving server reports an SPF pass for an aligned domain.
    pub spf_aligned: bool,
}

/// Everything the engine can tell about who sent a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageAuthentication {
    /// One per `DKIM-Signature` header field, top to bottom.
    pub dkim: Vec<DkimSignatureResult>,
    pub arc: ArcResult,
    /// The trusted `Authentication-Results` header fields, top to bottom.
    pub reported: Vec<ReportedAuthentication>,
    pub dmarc: DmarcResult,
}

/// The facts of a validated BIMI mark certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkCertificate {
    /// The issuing authority (organization, else common name).
    pub issuer: String,
    /// The certified organization (organization, else common name).
    pub subject: String,
    /// Seconds since the Unix epoch.
    pub not_before: i64,
    pub not_after: i64,
}

/// A sender's brand logo (BIMI) for a message that earned one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderLogo {
    /// The domain whose BIMI record supplied the logo: the author domain or
    /// its organizational domain.
    pub domain: String,
    pub selector: String,
    /// The logo: an SVG Tiny PS document.
    pub svg: Bytes,
    /// A mark certificate chaining to a trusted BIMI root names this
    /// domain and embeds this very logo.
    pub verified: bool,
    /// The validated certificate; present exactly when `verified`.
    pub certificate: Option<MarkCertificate>,
}

/// Which signature algorithm a DKIM signing key has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DkimAlgorithm {
    /// `rsa-sha256`; generated keys have 2048 bits.
    Rsa,
    /// `ed25519-sha256` (RFC 8463).
    Ed25519,
}

/// Where a DKIM signing key comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DkimKeySource {
    /// Generate a new key.
    Generate(DkimAlgorithm),
    /// An existing private key: PEM, PKCS #8 (`PRIVATE KEY`) or PKCS #1
    /// (`RSA PRIVATE KEY`). RSA keys need 2048 bits or more.
    Import { private_key: String },
}

/// An identity's DKIM signing setup and the record that publishes its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DkimKeyConfig {
    pub identity: IdentityId,
    /// The signing domain (`d=`).
    pub domain: String,
    pub selector: String,
    pub algorithm: DkimAlgorithm,
    /// The DNS name of the TXT record to publish:
    /// `<selector>._domainkey.<domain>`.
    pub record_name: String,
    /// The record's text, verbatim.
    pub record_value: String,
}
