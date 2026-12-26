//! BIMI (Brand Indicators for Message Identification): the sender's logo
//! and, when the domain publishes one, the mark certificate (VMC or CMC)
//! that vouches for it.
//!
//! A logo is shown only for a message whose author domain passes DMARC
//! with a policy that enforces (`p=quarantine` or `p=reject`, `pct=100` or
//! absent, `sp` not `none`). The assertion record
//! `<selector>._bimi.<domain>` comes from the author domain or, failing
//! that, its organizational domain; the selector is `default` unless a
//! `BIMI-Selector` header field that a DMARC-aligned DKIM signature covers
//! names another. The `lps=` and `avp=` tags are not used.
//!
//! The logo is fetched over HTTPS only (no redirect leaves HTTPS), is at
//! most 32 KiB and has to be an SVG Tiny PS document. The evidence
//! document (`a=`) decides `verified`: its certificate has to chain to a
//! BIMI mark root with the brand-indicator extended key usage, name the
//! author or organizational domain, and carry a logotype extension
//! (RFC 3709) whose embedded image hashes the same as the downloaded one.
//! Certificate Transparency proofs are not checked. The certificate is asked
//! about at its OCSP responder and its revocation lists (a revoked one
//! shows no logo at all); an answer that cannot be had counts for nothing.

use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use der::Decode;
use flate2::read::GzDecoder;
use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_net::Status;
use fluxmail_proto::{AuthVerdict, DmarcPolicy, MarkCertificate, MessageAuthentication};
use rustls_pki_types::{CertificateDer, SignatureVerificationAlgorithm, TrustAnchor, UnixTime};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use webpki::{EndEntityCert, KeyUsage, anchor_from_trusted_cert, ring};
use x509_cert::{
    Certificate,
    ext::pkix::{SubjectAltName, name::GeneralName},
    name::Name,
};

use crate::canon::Message;
use crate::dkim::{dns_name, get, same_or_subdomain, tags, trim_fws};
use crate::net::{Dns, Https, RevocationSource};
use crate::results::organizational_domain;

/// The size cap of a logo (and of its compressed form).
pub(crate) const LOGO_LIMIT: usize = 32 * 1024;
/// The size cap of an evidence document.
const EVIDENCE_LIMIT: usize = 64 * 1024;
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
/// `id-kp-BrandIndicatorforMessageIdentification` (1.3.6.1.5.5.7.3.31).
const BRAND_INDICATOR_EKU: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x1F];
/// The id-pe-logotype extension (1.3.6.1.5.5.7.1.12).
const LOGOTYPE: const_oid::ObjectIdentifier =
    const_oid::ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.1.12");
const SHA1_OID: &[u8] = &[0x2B, 0x0E, 0x03, 0x02, 0x1A];
const SHA256_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const SHA512_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];

/// The mark roots the BIMI Group lists CAs under: DigiCert, GlobalSign and
/// SSL.com, each with where it was obtained.
const OFFICIAL_ROOTS: &str = include_str!("bimi_roots.pem");

/// The roots a mark certificate has to chain to.
#[derive(Clone)]
pub struct BimiRoots {
    anchors: Vec<TrustAnchor<'static>>,
}

impl BimiRoots {
    /// The mark verifying authority roots that ship with FluxMail.
    pub fn official() -> Self {
        Self::from_pem(OFFICIAL_ROOTS).unwrap_or_else(|reason| {
            log::error!("the shipped BIMI roots are unusable: {reason}");
            Self {
                anchors: Vec::new(),
            }
        })
    }

    /// The roots in the PEM text (`CERTIFICATE` blocks; other lines are
    /// ignored).
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let certificates = pem_certificates(pem)?;
        Self::from_der(&certificates)
    }

    /// The roots given as DER certificates.
    pub fn from_der(certificates: &[Vec<u8>]) -> Result<Self, String> {
        let mut anchors = Vec::with_capacity(certificates.len());
        for der in certificates {
            let der = CertificateDer::from(der.as_slice());
            let anchor = anchor_from_trusted_cert(&der)
                .map_err(|error| format!("unusable root certificate: {error}"))?;
            anchors.push(anchor.to_owned());
        }
        Ok(Self { anchors })
    }

    /// How many roots there are.
    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }
}

/// Why a message earns no logo, or why its logo is not verified.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refused {
    #[error("the message has no single author domain")]
    NoAuthorDomain,
    #[error("the message does not pass DMARC")]
    DmarcNotPassed,
    #[error("the DMARC policy does not enforce (p=none, or sp=none)")]
    PolicyNotEnforcing,
    #[error("the DMARC policy applies to only part of the mail (pct below 100)")]
    PartialEnforcement,
    #[error("the domain publishes no BIMI record")]
    NoRecord,
    #[error("the domain publishes several BIMI records")]
    AmbiguousRecords,
    #[error("the domain declines BIMI")]
    Declined,
    #[error("the BIMI record names no logo")]
    NoLocation,
    #[error("a BIMI location has to be an https URL naming a host")]
    BadLocation,
    #[error("the logo cannot be downloaded: {0}")]
    LogoUnavailable(String),
    #[error("the logo is larger than 32 KiB")]
    LogoTooLarge,
    #[error("the logo is not an SVG Tiny PS document: {0}")]
    BadLogo(&'static str),
    #[error("the mark certificate of the logo was revoked")]
    MarkRevoked,
}

/// Why an evidence document does not vouch for the logo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EvidenceRefused {
    #[error("the evidence location has to be an https URL naming a host")]
    BadLocation,
    #[error("the evidence document holds no certificate")]
    NotACertificate,
    #[error("the certificate does not chain to a BIMI root with the brand indicator usage")]
    Chain,
    #[error("the certificate does not name the author domain")]
    Domain,
    #[error("the certificate has no logotype")]
    NoLogotype,
    #[error("the certificate's logotype is not the logo of the record")]
    LogoMismatch,
    #[error("the certificate was revoked by its issuer")]
    Revoked,
}

/// What a lookup can end in short of a logo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    Refused(Refused),
    /// A lookup or download that may succeed later.
    Retry(RemoteError),
}

impl From<Refused> for Failure {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// What the evidence document of a logo said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Evidence {
    /// The record names none.
    Absent,
    Valid(MarkCertificate),
    Refused(EvidenceRefused),
}

/// A logo and its standing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Logo {
    /// The domain whose record supplied it.
    pub(crate) domain: String,
    pub(crate) selector: String,
    /// The SVG as any thread can draw it, a copy of the published one.
    pub(crate) svg: String,
    pub(crate) evidence: Evidence,
}

/// What a message asks BIMI for, once DMARC allows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Request {
    pub(crate) author: String,
    pub(crate) organizational: String,
    pub(crate) selector: String,
}

/// Whether the message may have a logo, and which record to look for.
pub(crate) fn request(
    message: &Message<'_>,
    authentication: &MessageAuthentication,
) -> Result<Request, Refused> {
    let dmarc = &authentication.dmarc;
    let author = dmarc.from_domain.clone().ok_or(Refused::NoAuthorDomain)?;
    // A logo vouches for all that is shown beneath it.
    if dmarc.result != AuthVerdict::Pass || dmarc.unsigned_tail {
        return Err(Refused::DmarcNotPassed);
    }
    // The policy the record asks for this author: `sp` or `np` when the
    // record is a parent's, one level milder under `t=y` (RFC 9989).
    let policy = dmarc.effective_policy;
    if !matches!(policy, Some(DmarcPolicy::Quarantine | DmarcPolicy::Reject)) {
        return Err(Refused::PolicyNotEnforcing);
    }
    if dmarc.percent.is_some_and(|percent| percent != 100) {
        return Err(Refused::PartialEnforcement);
    }
    let organizational = dmarc
        .organizational_domain
        .clone()
        .unwrap_or_else(|| organizational_domain(&author));
    let selector = signed_selector(message, authentication, &author, &organizational)
        .unwrap_or_else(|| "default".to_owned());
    Ok(Request {
        organizational,
        author,
        selector,
    })
}

/// The selector of the one `BIMI-Selector` header field, when a passing
/// DKIM signature of an aligned domain covers it: anyone can add the field
/// on the way, so an uncovered one is ignored.
fn signed_selector(
    message: &Message<'_>,
    authentication: &MessageAuthentication,
    author: &str,
    organizational: &str,
) -> Option<String> {
    let mut fields = message
        .headers
        .iter()
        .filter(|field| field.is("BIMI-Selector"));
    let field = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let covered = authentication.dkim.iter().any(|signature| {
        signature.result == AuthVerdict::Pass
            && signature
                .signed_headers
                .iter()
                .any(|name| name == "bimi-selector")
            && match authentication.dmarc.dkim_alignment {
                fluxmail_proto::DmarcAlignment::Strict => {
                    signature.domain.eq_ignore_ascii_case(author)
                }
                fluxmail_proto::DmarcAlignment::Relaxed => {
                    same_or_subdomain(&signature.domain.to_ascii_lowercase(), organizational)
                }
            }
    });
    if !covered {
        return None;
    }
    let header = tags(field.value)?;
    let first = header.values().map(|tag| tag.start).min()?;
    let version = header.get("v")?;
    if version.value != "BIMI1" || version.start != first {
        return None;
    }
    let selector = get(&header, "s")?.to_ascii_lowercase();
    (!selector.contains('.') && dns_name(&selector)).then_some(selector)
}

/// The logo `request` asks for.
pub(crate) fn discover(
    dns: &dyn Dns,
    https: &dyn Https,
    revocation: &dyn RevocationSource,
    roots: &BimiRoots,
    request: &Request,
    now: u64,
) -> Result<Logo, Failure> {
    let (domain, record) = assertion(dns, request)?;
    let location = match record.location.as_deref() {
        None => return Err(Refused::NoLocation.into()),
        Some("") => return Err(Refused::Declined.into()),
        Some(location) => https_url(location).ok_or(Refused::BadLocation)?,
    };
    let bytes = match https.get(location, LOGO_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind == RemoteErrorKind::Protocol => {
            return Err(Refused::LogoUnavailable(error.to_string()).into());
        }
        Err(error) => return Err(Failure::Retry(error)),
    };
    let (published, svg) = logo(bytes)?;
    let evidence = match record.evidence.as_deref() {
        None | Some("") => Evidence::Absent,
        Some(location) => match https_url(location) {
            None => Evidence::Refused(EvidenceRefused::BadLocation),
            Some(location) => {
                evidence(https, revocation, roots, location, request, &published, now)?
            }
        },
    };
    Ok(Logo {
        domain,
        selector: request.selector.clone(),
        svg,
        evidence,
    })
}

struct Assertion {
    location: Option<String>,
    evidence: Option<String>,
}

/// The assertion record of the author domain, else of its organizational
/// domain.
fn assertion(dns: &dyn Dns, request: &Request) -> Result<(String, Assertion), Failure> {
    let mut domains = vec![request.author.as_str()];
    if request.organizational != request.author {
        domains.push(&request.organizational);
    }
    for domain in domains {
        let name = format!("{}._bimi.{domain}.", request.selector);
        let mut records: Vec<String> = dns
            .txt(&name)
            .map_err(Failure::Retry)?
            .into_iter()
            .filter(|record| is_bimi(record))
            .collect();
        match records.len() {
            0 => {}
            1 => {
                let record = records.pop().unwrap_or_default();
                let tags = tags(record.as_bytes()).ok_or(Refused::NoRecord)?;
                let text = |name| get(&tags, name).map(str::to_owned);
                return Ok((
                    domain.to_owned(),
                    Assertion {
                        location: text("l"),
                        evidence: text("a"),
                    },
                ));
            }
            _ => return Err(Refused::AmbiguousRecords.into()),
        }
    }
    Err(Refused::NoRecord.into())
}

/// Records that do not start with `v=BIMI1` are not BIMI records.
fn is_bimi(record: &str) -> bool {
    record
        .split(';')
        .next()
        .and_then(|first| first.split_once('='))
        .is_some_and(|(name, value)| trim_fws(name) == "v" && trim_fws(value) == "BIMI1")
}

/// `url` when it is `https://host[:443]/...` with a named host: no
/// credentials, no address literal, no single-label name.
fn https_url(url: &str) -> Option<&str> {
    let rest = url
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .and_then(|_| url.get(8..))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = match authority.rsplit_once(':') {
        Some((host, "443")) => host,
        Some(_) => return None,
        None => authority,
    };
    let named = host.contains('.')
        && dns_name(host)
        && host.parse::<IpAddr>().is_err()
        && !host
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
    named.then_some(url)
}

/// Decompresses `bytes` when they are an SVGZ file, and checks the
/// document: the published one, which a certificate embeds, and the copy of
/// it that is shown.
fn logo(bytes: Vec<u8>) -> Result<(Vec<u8>, String), Refused> {
    if bytes.len() > LOGO_LIMIT {
        return Err(Refused::LogoTooLarge);
    }
    let svg = decompress(bytes, LOGO_LIMIT).ok_or(Refused::LogoTooLarge)?;
    let copy = validate_svg(&svg).map_err(Refused::BadLogo)?;
    Ok((svg, copy))
}

/// `bytes` themselves, or what they inflate to when they are gzip data;
/// `None` when that is larger than `limit`.
fn decompress(bytes: Vec<u8>, limit: usize) -> Option<Vec<u8>> {
    if !bytes.starts_with(&[0x1F, 0x8B]) {
        return Some(bytes);
    }
    let mut output = Vec::new();
    let cap = u64::try_from(limit).ok()?.checked_add(1)?;
    GzDecoder::new(bytes.as_slice())
        .take(cap)
        .read_to_end(&mut output)
        .ok()?;
    (output.len() <= limit).then_some(output)
}

/// What SVG Tiny PS (draft-svg-tiny-ps-abrotman) allows of the elements
/// SVG Tiny 1.2 has: static drawing, no raster images, scripts, animation,
/// links, styling or other embedded content.
const ALLOWED_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "title",
    "desc",
    "metadata",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "use",
    "linearGradient",
    "radialGradient",
    "stop",
    "solidColor",
];

/// The copy of an allowed logo that any thread can draw.
fn validate_svg(svg: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(svg).map_err(|_| "it is not UTF-8")?;
    let document = roxmltree::Document::parse(text).map_err(|_| "it is not well-formed XML")?;
    if document.descendants().any(|node| node.is_pi()) {
        return Err("it has processing instructions");
    }
    let root = document.root_element();
    if root.tag_name().name() != "svg" || root.tag_name().namespace() != Some(SVG_NAMESPACE) {
        return Err("the root element is not svg in the SVG namespace");
    }
    if root.attribute("baseProfile") != Some("tiny-ps") {
        return Err("baseProfile is not tiny-ps");
    }
    if root.attribute("version") != Some("1.2") {
        return Err("version is not 1.2");
    }
    let mut titles = root
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "title");
    let title = titles.next().ok_or("it has no title")?;
    if titles.next().is_some() {
        return Err("it has several titles");
    }
    if title.text().is_none_or(|text| text.trim().is_empty()) {
        return Err("the title is empty");
    }
    for element in document.descendants().filter(roxmltree::Node::is_element) {
        let name = element.tag_name();
        if name.namespace() != Some(SVG_NAMESPACE) || !ALLOWED_ELEMENTS.contains(&name.name()) {
            return Err("it has an element SVG Tiny PS does not allow");
        }
        for attribute in element.attributes() {
            let local = attribute.name();
            if local.len() > 2
                && local
                    .get(..2)
                    .is_some_and(|start| start.eq_ignore_ascii_case("on"))
            {
                return Err("it has an event handler");
            }
            if local == "href" && !attribute.value().starts_with('#') {
                return Err("it refers to something outside the document");
            }
            if external_url(attribute.value()) {
                return Err("it refers to something outside the document");
            }
        }
    }
    fluxmail_engine::drawable_svg(text).ok_or("it takes too much to draw")
}

/// Whether a value uses `url(...)` with anything but a fragment.
fn external_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some((_, after)) = rest.split_once("url(") {
        let target = after.trim_start_matches([' ', '\t', '"', '\'']);
        if !target.starts_with('#') {
            return true;
        }
        rest = after;
    }
    false
}

/// Downloads the evidence document and decides whether it vouches for
/// `svg`. A download that may succeed later is a [`Failure::Retry`].
fn evidence(
    https: &dyn Https,
    revocation: &dyn RevocationSource,
    roots: &BimiRoots,
    location: &str,
    request: &Request,
    svg: &[u8],
    now: u64,
) -> Result<Evidence, Failure> {
    let document = match https.get(location, EVIDENCE_LIMIT) {
        Ok(document) => document,
        Err(error) if error.kind == RemoteErrorKind::Protocol => {
            return Ok(Evidence::Refused(EvidenceRefused::NotACertificate));
        }
        Err(error) => return Err(Failure::Retry(error)),
    };
    match vouches(&document, revocation, roots, request, svg, now) {
        Ok(certificate) => Ok(Evidence::Valid(certificate)),
        // A logo whose certificate was withdrawn is not shown at all.
        Err(EvidenceRefused::Revoked) => Err(Refused::MarkRevoked.into()),
        Err(refused) => Ok(Evidence::Refused(refused)),
    }
}

/// The most revocation URLs of each kind asked about one certificate.
const REVOCATION_ASKS: usize = 3;
/// The size cap of a revocation list or an OCSP response.
const REVOCATION_LIMIT: usize = 2 * 1024 * 1024;

/// Whether the issuer revoked `leaf` (DER), going by the first OCSP answer
/// or revocation list that can be used: OCSP first, as it is the shorter
/// document. Only the certificate itself is asked about, and only after the
/// chain verified, so a certificate nobody vouches for makes nobody fetch
/// anything.
///
/// Not knowing is not revoked: a responder that is down, or an answer that
/// is stale or about another certificate, leaves the certificate in use
/// (the same rule a TLS connection follows), and is logged.
fn revoked(
    source: &dyn RevocationSource,
    leaf: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    roots: &[TrustAnchor<'static>],
    now: u64,
) -> bool {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let leaf = leaf.as_ref();
    let judge = |what: &str, url: &str, status: Status| match status {
        Status::Good => Some(false),
        Status::Revoked => Some(true),
        Status::Unknown(why) => {
            log::debug!("the {what} at {url} does not settle revocation: {why}");
            None
        }
    };
    match fluxmail_net::ocsp_request(leaf, intermediates, roots) {
        Ok(request) => {
            for url in fluxmail_net::ocsp_urls(leaf).iter().take(REVOCATION_ASKS) {
                match source.ocsp(url, &request, REVOCATION_LIMIT) {
                    Ok(response) => {
                        let status =
                            fluxmail_net::ocsp_status(&response, leaf, intermediates, roots, now);
                        if let Some(answer) = judge("OCSP response", url, status) {
                            return answer;
                        }
                    }
                    Err(error) => log::debug!("the OCSP responder at {url} fails: {error}"),
                }
            }
        }
        Err(why) => log::debug!("no OCSP request can be made: {why}"),
    }
    for url in fluxmail_net::crl_urls(leaf).iter().take(REVOCATION_ASKS) {
        match source.crl(url, REVOCATION_LIMIT) {
            Ok(list) => {
                let status = fluxmail_net::crl_status(&list, leaf, intermediates, roots, now);
                if let Some(answer) = judge("revocation list", url, status) {
                    return answer;
                }
            }
            Err(error) => log::debug!("the revocation list at {url} cannot be fetched: {error}"),
        }
    }
    false
}

/// The signature algorithms certificate chains may use (the `ring` backend
/// of `rustls-webpki` offers no ready-made list).
static CHAIN_ALGORITHMS: &[&dyn SignatureVerificationAlgorithm] = &[
    ring::ECDSA_P256_SHA256,
    ring::ECDSA_P256_SHA384,
    ring::ECDSA_P384_SHA256,
    ring::ECDSA_P384_SHA384,
    ring::RSA_PKCS1_2048_8192_SHA256,
    ring::RSA_PKCS1_2048_8192_SHA384,
    ring::RSA_PKCS1_2048_8192_SHA512,
    ring::RSA_PKCS1_3072_8192_SHA384,
    ring::ED25519,
];

fn vouches(
    document: &[u8],
    revocation: &dyn RevocationSource,
    roots: &BimiRoots,
    request: &Request,
    svg: &[u8],
    now: u64,
) -> Result<MarkCertificate, EvidenceRefused> {
    let text = std::str::from_utf8(document).map_err(|_| EvidenceRefused::NotACertificate)?;
    let chain = pem_certificates(text).map_err(|_| EvidenceRefused::NotACertificate)?;
    let (leaf, intermediates) = chain
        .split_first()
        .ok_or(EvidenceRefused::NotACertificate)?;
    let leaf_der = CertificateDer::from(leaf.as_slice());
    let intermediates: Vec<CertificateDer<'_>> = intermediates
        .iter()
        .map(|der| CertificateDer::from(der.as_slice()))
        .collect();
    let end_entity =
        EndEntityCert::try_from(&leaf_der).map_err(|_| EvidenceRefused::NotACertificate)?;
    end_entity
        .verify_for_usage(
            CHAIN_ALGORITHMS,
            &roots.anchors,
            &intermediates,
            UnixTime::since_unix_epoch(Duration::from_secs(now)),
            KeyUsage::required(BRAND_INDICATOR_EKU),
            None,
            None,
        )
        .map_err(|_| EvidenceRefused::Chain)?;
    let certificate = Certificate::from_der(leaf).map_err(|_| EvidenceRefused::NotACertificate)?;
    let extensions = certificate
        .tbs_certificate
        .extensions
        .as_deref()
        .unwrap_or_default();
    let names: Vec<String> = extensions
        .iter()
        .filter(|extension| extension.extn_id == const_oid::db::rfc5280::ID_CE_SUBJECT_ALT_NAME)
        .filter_map(|extension| SubjectAltName::from_der(extension.extn_value.as_bytes()).ok())
        .flat_map(|alternative| alternative.0)
        .filter_map(|name| match name {
            GeneralName::DnsName(name) => Some(name.to_string().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if !names_match(&names, request) {
        return Err(EvidenceRefused::Domain);
    }
    let logotype = extensions
        .iter()
        .find(|extension| extension.extn_id == LOGOTYPE)
        .ok_or(EvidenceRefused::NoLogotype)?;
    if !logotype_embeds(logotype.extn_value.as_bytes(), svg) {
        return Err(EvidenceRefused::LogoMismatch);
    }
    if revoked(revocation, &leaf_der, &intermediates, &roots.anchors, now) {
        return Err(EvidenceRefused::Revoked);
    }
    let validity = &certificate.tbs_certificate.validity;
    let seconds = |time: x509_cert::time::Time| {
        i64::try_from(time.to_unix_duration().as_secs()).unwrap_or_default()
    };
    Ok(MarkCertificate {
        issuer: describe(&certificate.tbs_certificate.issuer),
        subject: describe(&certificate.tbs_certificate.subject),
        not_before: seconds(validity.not_before),
        not_after: seconds(validity.not_after),
    })
}

/// The domain check of draft-fetch-validation-vmc §5.2: a name that has
/// the `_bimi` label has to be `<selector>._bimi.<domain>` for the author
/// or organizational domain; any other name has to be that domain.
fn names_match(names: &[String], request: &Request) -> bool {
    let selectors = [&request.author, &request.organizational]
        .map(|domain| format!("{}._bimi.{domain}", request.selector));
    names.iter().any(|name| {
        let name = name.trim_end_matches('.');
        if name.contains("_bimi") {
            selectors.iter().any(|wanted| wanted == name)
        } else {
            name == request.author || name == request.organizational
        }
    })
}

/// The organization of a name, else its common name.
fn describe(name: &Name) -> String {
    let attribute = |oid: const_oid::ObjectIdentifier| {
        name.0
            .iter()
            .flat_map(|rdn| rdn.0.iter())
            .find(|attribute| attribute.oid == oid)
            .and_then(|attribute| {
                let value = &attribute.value;
                value
                    .decode_as::<der::asn1::Utf8StringRef<'_>>()
                    .map(|text| text.as_str().to_owned())
                    .or_else(|_| {
                        value
                            .decode_as::<der::asn1::PrintableStringRef<'_>>()
                            .map(|text| text.as_str().to_owned())
                    })
                    .ok()
            })
    };
    attribute(const_oid::db::rfc4519::O)
        .or_else(|| attribute(const_oid::db::rfc4519::CN))
        .unwrap_or_default()
}

/// Whether the subject logo of a logotype extension (RFC 3709) embeds an
/// SVG that hashes as it declares and is `svg`.
fn logotype_embeds(extension: &[u8], svg: &[u8]) -> bool {
    let Some((0x30, extension, _)) = tlv(extension) else {
        return false;
    };
    // subjectLogo [2] EXPLICIT LogotypeInfo; `direct` [0] IMPLICIT
    // LogotypeData, whose `image` is a SEQUENCE OF LogotypeImage.
    let Some(subject) = children(extension)
        .into_iter()
        .find(|(tag, _)| *tag == 0xA2)
    else {
        return false;
    };
    children(subject.1)
        .into_iter()
        .filter(|(tag, _)| *tag == 0xA0)
        .flat_map(|(_, data)| children(data))
        .filter(|(tag, _)| *tag == 0x30)
        .flat_map(|(_, images)| children(images))
        .filter(|(tag, _)| *tag == 0x30)
        .filter_map(|(_, image)| children(image).into_iter().next())
        .filter(|(tag, _)| *tag == 0x30)
        .any(|(_, details)| details_embed(details, svg))
}

/// One `LogotypeDetails`: media type, hashes and URIs.
fn details_embed(details: &[u8], svg: &[u8]) -> bool {
    let parts = children(details);
    let sequence = |index: usize| {
        parts
            .iter()
            .filter(|(tag, _)| *tag == 0x30)
            .nth(index)
            .map(|(_, value)| children(value))
            .unwrap_or_default()
    };
    let media_ok = parts.iter().any(|(tag, value)| {
        *tag == 0x16
            && std::str::from_utf8(value).is_ok_and(|media| media.starts_with("image/svg+xml"))
    });
    if !media_ok {
        return false;
    }
    let hashes: Vec<(&[u8], &[u8])> = sequence(0)
        .into_iter()
        .filter(|(tag, _)| *tag == 0x30)
        .filter_map(|(_, pair)| {
            let pair = children(pair);
            let algorithm = children(pair.first().filter(|(tag, _)| *tag == 0x30)?.1);
            let oid = algorithm.first().filter(|(tag, _)| *tag == 0x06)?.1;
            let digest = pair.get(1).filter(|(tag, _)| *tag == 0x04)?.1;
            Some((oid, digest))
        })
        .collect();
    let embedded: Vec<Vec<u8>> = sequence(1)
        .into_iter()
        .filter(|(tag, _)| *tag == 0x16)
        .filter_map(|(_, uri)| std::str::from_utf8(uri).ok().and_then(data_uri))
        .collect();
    embedded.iter().any(|image| {
        image == svg
            && hashes
                .iter()
                .any(|(oid, declared)| digest(oid, image).is_some_and(|actual| actual == *declared))
    })
}

/// The bytes of a `data:` URI with base64 content, inflated when gzip.
fn data_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let (header, content) = rest.split_once(',')?;
    if !header.split(';').any(|part| part == "base64") {
        return None;
    }
    let bytes = STANDARD.decode(content.trim()).ok()?;
    decompress(bytes, LOGO_LIMIT)
}

fn digest(oid: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    Some(match oid {
        SHA1_OID => Sha1::digest(data).to_vec(),
        SHA256_OID => Sha256::digest(data).to_vec(),
        SHA384_OID => Sha384::digest(data).to_vec(),
        SHA512_OID => Sha512::digest(data).to_vec(),
        _ => return None,
    })
}

/// One DER element: its tag, its content and what follows it.
fn tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 {
            return None;
        }
        let (digits, rest) = rest.split_at_checked(count)?;
        let length = digits.iter().try_fold(0_usize, |length, byte| {
            length.checked_mul(256)?.checked_add(usize::from(*byte))
        })?;
        (length, rest)
    };
    let (value, rest) = rest.split_at_checked(length)?;
    Some((tag, value, rest))
}

/// The elements inside a constructed element's content; empty when that
/// is not well-formed DER.
fn children(mut input: &[u8]) -> Vec<(u8, &[u8])> {
    let mut elements = Vec::new();
    while !input.is_empty() {
        let Some((tag, value, rest)) = tlv(input) else {
            return Vec::new();
        };
        elements.push((tag, value));
        input = rest;
    }
    elements
}

/// The DER of every `CERTIFICATE` block in `text`, in order.
pub(crate) fn pem_certificates(text: &str) -> Result<Vec<Vec<u8>>, String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut certificates = Vec::new();
    let mut body: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line == BEGIN {
            body = Some(String::new());
        } else if line == END {
            let encoded = body.take().ok_or("an END line without a BEGIN line")?;
            let der = STANDARD
                .decode(encoded)
                .map_err(|_| "a certificate is not base64")?;
            certificates.push(der);
        } else if let Some(encoded) = &mut body {
            encoded.push_str(line);
        }
    }
    if body.is_some() {
        return Err("a certificate block is not closed".to_owned());
    }
    Ok(certificates)
}
