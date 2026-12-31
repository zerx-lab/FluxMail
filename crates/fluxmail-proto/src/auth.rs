//! Message authentication (DKIM, ARC, SPF as the receiving server reports
//! it, DMARC), the sender logo (BIMI) and DKIM signing keys.

use std::net::IpAddr;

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
    /// The body goes on after the signed octets, or may do so: anyone can
    /// have written that part.
    #[serde(default)]
    pub unsigned_tail: bool,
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

/// Which identity an SPF check evaluated (RFC 7208 section 2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpfIdentity {
    /// The envelope sender (`MAIL FROM`).
    MailFrom,
    /// The `HELO`/`EHLO` name: the envelope sender was empty (a bounce), so
    /// `postmaster@<helo>` stands in for it.
    Helo,
}

/// An SPF check made on this device (RFC 7208), used only when the
/// account's receiving server reports no SPF result of its own. The
/// address it checks is the one the receiving infrastructure's border
/// server accepted the message from, read from the `Received` chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpfCheck {
    pub result: SpfVerdict,
    pub identity: SpfIdentity,
    /// The domain checked: that of the envelope sender, or the `HELO` name.
    pub domain: String,
    /// The address the message came from.
    pub client_ip: IpAddr,
    /// The `HELO` name the client gave, when the `Received` field has one.
    pub helo: Option<String>,
    /// The explanation string (`exp=`) the domain gives for a `Fail`.
    pub explanation: Option<String>,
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
    /// The author domain that verdict is about (`header.from`).
    #[serde(default)]
    pub dmarc_domain: Option<String>,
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

/// What the `psd` tag of a DMARC record (RFC 9989) says about its domain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmarcPsd {
    /// No `psd` tag, or `psd=u`: the domain may or may not be an
    /// organizational domain.
    #[default]
    Unspecified,
    /// `psd=y`: a public suffix domain; the organizational domain lies one
    /// label below it.
    Public,
    /// `psd=n`: not a public suffix domain; it is its own organizational
    /// domain.
    Organizational,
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
    /// server's SPF result aligns with it; `TempError`: nothing aligns, but
    /// a check of an aligned domain got no answer.
    pub result: AuthVerdict,
    pub reason: Option<String>,
    /// The `From` domain (the author domain).
    pub from_domain: Option<String>,
    /// The domain whose DMARC record applies: the author domain, its
    /// organizational domain or the public suffix domain above them.
    pub record_domain: Option<String>,
    /// The record's `p=`.
    pub policy: Option<DmarcPolicy>,
    /// The record's `sp=`, when it has one.
    pub subdomain_policy: Option<DmarcPolicy>,
    /// The record's `np=`, when it has one: the policy for subdomains that
    /// do not exist (RFC 9989).
    #[serde(default)]
    pub non_existent_subdomain_policy: Option<DmarcPolicy>,
    /// The record's `psd=` flag.
    #[serde(default)]
    pub psd: DmarcPsd,
    /// The record's `t=y`: the owner is testing the policy and asks
    /// receivers to treat a failure one level milder.
    #[serde(default)]
    pub testing: bool,
    /// The organizational domain of the author domain, found by the DNS
    /// tree walk (RFC 9989 section 4.10).
    #[serde(default)]
    pub organizational_domain: Option<String>,
    /// The policy the domain owner asks for on a failure of this message:
    /// `p=`, or `sp=`/`np=` when the record is a parent domain's and the
    /// author domain is an existing or a non-existent subdomain of it, and
    /// one level milder under `t=y`. `None` when no record applies.
    #[serde(default)]
    pub effective_policy: Option<DmarcPolicy>,
    /// The record's `pct=`, when it has one (RFC 7489; RFC 9989 dropped it).
    pub percent: Option<u8>,
    pub dkim_alignment: DmarcAlignment,
    pub spf_alignment: DmarcAlignment,
    /// A passing DKIM signature of an aligned domain exists.
    pub dkim_aligned: bool,
    /// A passing SPF result for an aligned domain exists: the receiving
    /// server's own report, or else the check made here.
    pub spf_aligned: bool,
    /// The pass rests only on signatures that leave the end of the body
    /// unsigned.
    #[serde(default)]
    pub unsigned_tail: bool,
    /// The message has more than one `From` header field, which RFC 5322
    /// forbids: programs disagree on which one to show. Several addresses in
    /// one field are allowed and do not count.
    #[serde(default)]
    pub several_from: bool,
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
    /// The SPF check made here, only when no trusted report carries an SPF
    /// result and the `Received` chain names the connecting address.
    #[serde(default)]
    pub spf: Option<SpfCheck>,
    /// A mail server received the message. False only for a copy that never
    /// travelled, such as the one kept of a sent message.
    #[serde(default = "arrived")]
    pub arrived: bool,
}

fn arrived() -> bool {
    true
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
    /// The logo: an SVG document of plain shapes, copied from the published
    /// one.
    pub svg: Bytes,
    /// A mark certificate chaining to a trusted BIMI root names this
    /// domain and embeds this very logo.
    pub verified: bool,
    /// The validated certificate; present exactly when `verified`.
    pub certificate: Option<MarkCertificate>,
}

/// The brand logo a sender domain showed on a message that earned it,
/// which the domain's other mail shows as well (see
/// [`Query::SenderLogos`](crate::Query::SenderLogos)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainLogo {
    /// The domain of the `From` address, as [`author_domain`] gives it.
    pub domain: String,
    pub logo: SenderLogo,
}

/// A sender domain's website icon (its `apple-touch-icon` or favicon): the
/// picture of its mail when it has no brand logo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteIcon {
    /// `image/png` or `image/jpeg`.
    pub media_type: String,
    pub data: Bytes,
}

/// The website icon of a sender domain (see
/// [`Query::SiteIcons`](crate::Query::SiteIcons)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainIcon {
    /// The domain of the `From` address, as [`author_domain`] gives it.
    pub domain: String,
    pub icon: SiteIcon,
}

/// Local pictures for a sender domain, including known misses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainPictures {
    pub domain: String,
    pub logo: Option<SenderLogo>,
    pub icon: Option<SiteIcon>,
}

impl DomainPictures {
    pub const BATCH: usize = 64;
}

/// The domain of a `From` address that keys its [`DomainLogo`]: what
/// follows the last `@`, ASCII-lowercased; `None` when there is nothing
/// there.
pub fn author_domain(address: &str) -> Option<String> {
    let (_, domain) = address.trim().rsplit_once('@')?;
    (!domain.is_empty()).then(|| domain.to_ascii_lowercase())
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
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DkimKeySource {
    /// Generate a new key.
    Generate(DkimAlgorithm),
    /// An existing private key: PEM, PKCS #8 (`PRIVATE KEY`) or PKCS #1
    /// (`RSA PRIVATE KEY`). RSA keys need 2048 bits or more.
    Import {
        #[debug(skip)]
        private_key: String,
    },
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

/// What DNS holds at the name of an identity's DKIM record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DkimPublication {
    /// The key the identity signs with: receivers can check the signatures.
    Published,
    /// No record. A new one can take hours to be seen everywhere.
    Missing,
    /// A record that does not publish the identity's key.
    Different,
}

#[cfg(test)]
mod tests {
    use super::author_domain;

    #[test]
    fn the_author_domain_is_the_lowercase_part_after_the_last_at() {
        assert_eq!(
            author_domain("News@Mail.Example.ORG").as_deref(),
            Some("mail.example.org")
        );
        assert_eq!(
            author_domain("\"a@b\"@example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(author_domain("nobody"), None);
        assert_eq!(author_domain("nobody@"), None);
    }
}
