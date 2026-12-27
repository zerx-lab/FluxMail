//! Whether the issuers of a chain's certificates have revoked them: OCSP
//! (RFC 6960) answers, asked of the responder the certificate names, and
//! certificate revocation lists (RFC 5280 section 5), fetched from the
//! distribution point it names.
//!
//! Nothing here opens a connection: documents come through
//! [`KeyLookup::fetch`], which the host implements with its own network
//! policy. An answer is checked (its signature, its freshness, that it is
//! about this certificate) before it counts, and what was learned is kept
//! until its `nextUpdate`, so reading the next message of a sender asks
//! nobody. A responder that cannot be reached or whose answer cannot be
//! used does not fail a signature: the caller gets [`Revocation::Unknown`]
//! and says so in the signature's note.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use const_oid::db::rfc5280::{
    ID_AD_OCSP, ID_CE_AUTHORITY_KEY_IDENTIFIER, ID_CE_CRL_NUMBER, ID_CE_CRL_REASONS,
    ID_CE_DELTA_CRL_INDICATOR, ID_CE_FRESHEST_CRL, ID_CE_ISSUER_ALT_NAME,
    ID_CE_ISSUING_DISTRIBUTION_POINT, ID_KP_OCSP_SIGNING,
};
use const_oid::db::rfc6960::ID_PKIX_OCSP_BASIC;
use der::asn1::{Null, OctetString};
use der::{Decode, Encode};
use fluxmail_engine::{Clock, CryptoError, Fetch, KeyLookup, Revocation};
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use x509_cert::crl::CertificateList;
use x509_cert::ext::Extension;
use x509_cert::ext::pkix::name::{DistributionPointName, GeneralName};
use x509_cert::ext::pkix::{
    AuthorityInfoAccessSyntax, CrlDistributionPoints, CrlReason, ExtendedKeyUsage,
    IssuingDistributionPoint,
};
use x509_ocsp::{
    BasicOcspResponse, CertId, CertStatus, OcspRequest, OcspResponse, OcspResponseStatus, Request,
    ResponderId, TbsRequest, Version,
};

use super::cert::{Cert, signed_part};
use super::chain::{Link, is_web_url, issued_by, signature_holds};
use super::keys::Hash;

/// How far a clock may be off the responder's before its answer is "from
/// the future".
const SKEW: i64 = 300;

/// How long an answer without `nextUpdate` is good for.
const NO_NEXT_UPDATE: i64 = 3600;

/// The longest an answer is kept, whatever its `nextUpdate` says.
const LONGEST_KEPT: i64 = 7 * 24 * 3600;

/// How long a failure to get an answer is remembered, so that a down
/// responder is not asked again for every message.
const RETRY_AFTER: i64 = 300;

/// How long a fetched issuer certificate is kept.
const ISSUER_KEPT: i64 = 24 * 3600;

/// How many entries of each kind the cache holds before it drops the
/// expired.
const CAPACITY: usize = 512;

/// What was learned about revocation and about where certificates are, kept
/// until it expires.
pub(crate) struct Cache {
    /// The host's clock, which bounds how long one search for issuers goes
    /// on asking the network.
    pub(super) clock: Arc<dyn Clock>,
    /// By certificate fingerprint: what the issuer says, and until when.
    verdicts: Mutex<HashMap<String, (Revocation, i64)>>,
    /// By URL: a fetched CRL or issuer certificate, and until when. An
    /// empty document remembers a failed fetch.
    documents: Mutex<HashMap<String, (Vec<u8>, i64)>>,
}

fn make_room<V>(entries: &mut HashMap<String, (V, i64)>, now: i64) {
    if entries.len() >= CAPACITY {
        entries.retain(|_, (_, until)| *until > now);
        if entries.len() >= CAPACITY {
            entries.clear();
        }
    }
}

impl Cache {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            verdicts: Mutex::default(),
            documents: Mutex::default(),
        }
    }

    fn verdict(&self, key: &str, now: i64) -> Option<Revocation> {
        let verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        verdicts
            .get(key)
            .filter(|(_, until)| *until > now)
            .map(|(verdict, _)| verdict.clone())
    }

    fn remember_verdict(&self, key: String, verdict: Revocation, until: i64, now: i64) {
        let mut verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        make_room(&mut verdicts, now);
        verdicts.insert(key, (verdict, until));
    }

    /// The document kept for `url`; `Some` of an empty one means the last
    /// fetch failed.
    pub fn document(&self, url: &str, now: i64) -> Option<Vec<u8>> {
        let documents = self
            .documents
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        documents
            .get(url)
            .filter(|(_, until)| *until > now)
            .map(|(bytes, _)| bytes.clone())
    }

    pub fn remember_document(&self, url: &str, bytes: Vec<u8>, until: i64, now: i64) {
        let mut documents = self
            .documents
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        make_room(&mut documents, now);
        documents.insert(url.to_owned(), (bytes, until));
    }

    /// Keeps an issuer certificate fetched from `url`.
    pub fn remember_issuer(&self, url: &str, bytes: Vec<u8>, now: i64) {
        self.remember_document(url, bytes, now.saturating_add(ISSUER_KEPT), now);
    }

    /// Remembers that fetching `url` failed.
    pub fn remember_failure(&self, url: &str, now: i64) {
        self.remember_document(url, Vec::new(), now.saturating_add(RETRY_AFTER), now);
    }
}

fn unix(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

fn date(time: der::DateTime) -> String {
    format!("{:04}-{:02}-{:02}", time.year(), time.month(), time.day())
}

/// The URLs of `cert`'s AIA entries with `method`, and of its CRL
/// distribution points, that a fetcher may be asked for.
fn ocsp_urls(cert: &Cert) -> Vec<String> {
    let Ok(Some((_, AuthorityInfoAccessSyntax(access)))) = cert
        .parsed
        .tbs_certificate
        .get::<AuthorityInfoAccessSyntax>()
    else {
        return Vec::new();
    };
    access
        .iter()
        .filter(|description| description.access_method == ID_AD_OCSP)
        .filter_map(|description| match &description.access_location {
            GeneralName::UniformResourceIdentifier(url) => Some(url.as_str().to_owned()),
            _ => None,
        })
        .filter(|url| is_web_url(url))
        .collect()
}

/// Distribution points that cover every reason and are published by the
/// certificate's own issuer: the others (partitioned or indirect lists)
/// are not read.
fn crl_urls(cert: &Cert) -> Vec<String> {
    let Ok(Some((_, CrlDistributionPoints(points)))) =
        cert.parsed.tbs_certificate.get::<CrlDistributionPoints>()
    else {
        return Vec::new();
    };
    points
        .iter()
        .filter(|point| point.reasons.is_none() && point.crl_issuer.is_none())
        .filter_map(|point| match &point.distribution_point {
            Some(DistributionPointName::FullName(names)) => Some(names),
            _ => None,
        })
        .flatten()
        .filter_map(|name| match name {
            GeneralName::UniformResourceIdentifier(url) => Some(url.as_str().to_owned()),
            _ => None,
        })
        .filter(|url| is_web_url(url))
        .collect()
}

/// What an answer says of a certificate, and until when it stands.
struct Answer {
    revoked: Option<String>,
    until: i64,
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn reason_text(reason: Option<CrlReason>) -> String {
    let words = match reason {
        Some(CrlReason::KeyCompromise) => "key compromise",
        Some(CrlReason::CaCompromise) => "authority compromise",
        Some(CrlReason::AffiliationChanged) => "affiliation changed",
        Some(CrlReason::Superseded) => "superseded",
        Some(CrlReason::CessationOfOperation) => "cessation of operation",
        Some(CrlReason::CertificateHold) => "on hold",
        Some(CrlReason::PrivilegeWithdrawn) => "privilege withdrawn",
        Some(CrlReason::AaCompromise) => "attribute authority compromise",
        Some(CrlReason::Unspecified | CrlReason::RemoveFromCRL) | None => return String::new(),
    };
    format!(" ({words})")
}

fn revoked_text(on: der::DateTime, reason: Option<CrlReason>) -> String {
    format!(
        "was revoked by its issuer on {}{}",
        date(on),
        reason_text(reason)
    )
}

fn until(next_update: Option<i64>, now: i64) -> i64 {
    next_update
        .unwrap_or_else(|| now.saturating_add(NO_NEXT_UPDATE))
        .min(now.saturating_add(LONGEST_KEPT))
}

// ---------------------------------------------------------------------
// OCSP
// ---------------------------------------------------------------------

fn ocsp_request(cert: &Cert, issuer: &SubjectPublicKeyInfoOwned) -> Result<Vec<u8>, String> {
    // SHA-1 names the issuer in a request: every responder answers it.
    let hash = Hash::Sha1;
    let name_hash = OctetString::new(hash.hash(&cert.issuer_der())).map_err(failed)?;
    let key_hash =
        OctetString::new(hash.hash(issuer.subject_public_key.raw_bytes())).map_err(failed)?;
    let request = OcspRequest {
        tbs_request: TbsRequest {
            version: Version::V1,
            requestor_name: None,
            request_list: vec![Request {
                req_cert: CertId {
                    hash_algorithm: AlgorithmIdentifierOwned {
                        oid: hash.oid(),
                        parameters: Some(Null.into()),
                    },
                    issuer_name_hash: name_hash,
                    issuer_key_hash: key_hash,
                    serial_number: cert.parsed.tbs_certificate.serial_number.clone(),
                },
                single_request_extensions: None,
            }],
            request_extensions: None,
        },
        optional_signature: None,
    };
    request.to_der().map_err(failed)
}

/// Whether `responder` names the certificate `cert`.
fn names_responder(responder: &ResponderId, cert: &Cert) -> bool {
    match responder {
        ResponderId::ByName(name) => name.to_der().is_ok_and(|der| der == cert.subject_der()),
        ResponderId::ByKey(hash) => {
            hash.as_bytes()
                == Hash::Sha1.hash(
                    cert.parsed
                        .tbs_certificate
                        .subject_public_key_info
                        .subject_public_key
                        .raw_bytes(),
                )
        }
    }
}

/// Whether the response was signed by the issuer or by a responder the
/// issuer delegated to (RFC 6960 section 4.2.2.2): a certificate it
/// carries that the issuer signed, valid now and for OCSP signing.
fn response_signed(
    basic: &BasicOcspResponse,
    signed: &[u8],
    issuer: &SubjectPublicKeyInfoOwned,
    now: i64,
) -> bool {
    if signature_holds(
        signed,
        &basic.signature_algorithm,
        &basic.signature,
        issuer,
        true,
    ) {
        return true;
    }
    basic.certs.iter().flatten().any(|delegate| {
        let Ok(delegate) = Cert::from_parsed(delegate.clone()) else {
            return false;
        };
        let summary = delegate.summary();
        let for_ocsp = matches!(
            delegate.parsed.tbs_certificate.get::<ExtendedKeyUsage>(),
            Ok(Some((_, ExtendedKeyUsage(usages)))) if usages.contains(&ID_KP_OCSP_SIGNING)
        );
        names_responder(&basic.tbs_response_data.responder_id, &delegate)
            && for_ocsp
            && summary.created <= now.saturating_add(SKEW)
            && now <= summary.expires
            && issued_by(&delegate, issuer)
            && signature_holds(
                signed,
                &basic.signature_algorithm,
                &basic.signature,
                &delegate.parsed.tbs_certificate.subject_public_key_info,
                true,
            )
    })
}

fn ocsp_answer(
    bytes: &[u8],
    cert: &Cert,
    issuer: &SubjectPublicKeyInfoOwned,
    now: i64,
) -> Result<Answer, String> {
    let response = OcspResponse::from_der(bytes).map_err(failed)?;
    if response.response_status != OcspResponseStatus::Successful {
        return Err(format!(
            "the responder answered {:?}",
            response.response_status
        ));
    }
    let inner = response
        .response_bytes
        .ok_or_else(|| "the responder's answer has no content".to_owned())?;
    if inner.response_type != ID_PKIX_OCSP_BASIC {
        return Err("the responder's answer is not a basic OCSP response".into());
    }
    let basic_der = inner.response.as_bytes();
    let basic = BasicOcspResponse::from_der(basic_der).map_err(failed)?;
    let signed = signed_part(basic_der).ok_or_else(|| "the answer is malformed".to_owned())?;
    if !response_signed(&basic, signed, issuer, now) {
        return Err("the answer's signature does not verify".into());
    }
    let issuer_name = cert.issuer_der();
    let single = basic
        .tbs_response_data
        .responses
        .iter()
        .find(|single| {
            let id = &single.cert_id;
            Hash::from_oid(&id.hash_algorithm.oid).is_some_and(|hash| {
                id.issuer_name_hash.as_bytes() == hash.hash(&issuer_name)
                    && id.issuer_key_hash.as_bytes()
                        == hash.hash(issuer.subject_public_key.raw_bytes())
                    && id.serial_number == cert.parsed.tbs_certificate.serial_number
            })
        })
        .ok_or_else(|| "the answer is about other certificates".to_owned())?;
    let this_update = unix(single.this_update.0.to_unix_duration());
    let next_update = single
        .next_update
        .map(|time| unix(time.0.to_unix_duration()));
    if this_update > now.saturating_add(SKEW) {
        return Err("the answer is dated in the future".into());
    }
    match next_update {
        Some(next) if next < now => return Err("the answer is out of date".into()),
        None if now.saturating_sub(this_update) > NO_NEXT_UPDATE * 24 => {
            return Err("the answer is out of date".into());
        }
        _ => {}
    }
    match single.cert_status {
        CertStatus::Good(_) => Ok(Answer {
            revoked: None,
            until: until(next_update, now),
        }),
        CertStatus::Revoked(info) => Ok(Answer {
            revoked: Some(revoked_text(
                info.revocation_time.0.to_date_time(),
                info.revocation_reason,
            )),
            until: until(next_update, now),
        }),
        CertStatus::Unknown(_) => Err("the responder does not know the certificate".into()),
    }
}

// ---------------------------------------------------------------------
// CRL
// ---------------------------------------------------------------------

/// The extensions of a CRL this module understands. A critical one outside
/// the list means the list says something it cannot honour.
fn crl_extensions_ok(extensions: &[Extension]) -> Result<(), String> {
    for extension in extensions {
        let known = [
            ID_CE_AUTHORITY_KEY_IDENTIFIER,
            ID_CE_CRL_NUMBER,
            ID_CE_FRESHEST_CRL,
            ID_CE_ISSUER_ALT_NAME,
            ID_CE_ISSUING_DISTRIBUTION_POINT,
        ];
        if extension.extn_id == ID_CE_DELTA_CRL_INDICATOR {
            return Err("the list is a delta list".into());
        }
        if extension.critical && !known.contains(&extension.extn_id) {
            return Err(format!(
                "the list has a critical extension this build does not understand ({})",
                extension.extn_id
            ));
        }
    }
    Ok(())
}

fn crl_answer(
    bytes: &[u8],
    cert: &Cert,
    issuer: &SubjectPublicKeyInfoOwned,
    now: i64,
) -> Result<Answer, String> {
    let list = CertificateList::from_der(bytes).map_err(failed)?;
    let tbs = &list.tbs_cert_list;
    if tbs.issuer.to_der().map_err(failed)? != cert.issuer_der() {
        return Err("the list is not the issuer's".into());
    }
    let signed = signed_part(bytes).ok_or_else(|| "the list is malformed".to_owned())?;
    if !signature_holds(
        signed,
        &list.signature_algorithm,
        &list.signature,
        issuer,
        true,
    ) {
        return Err("the list's signature does not verify".into());
    }
    if unix(tbs.this_update.to_unix_duration()) > now.saturating_add(SKEW) {
        return Err("the list is dated in the future".into());
    }
    let next_update = tbs
        .next_update
        .map(|time| unix(time.to_unix_duration()))
        .ok_or_else(|| "the list says nothing of when it is replaced".to_owned())?;
    if next_update < now {
        return Err("the list is out of date".into());
    }
    let extensions = tbs.crl_extensions.as_deref().unwrap_or_default();
    crl_extensions_ok(extensions)?;
    if let Some(extension) = extensions
        .iter()
        .find(|extension| extension.extn_id == ID_CE_ISSUING_DISTRIBUTION_POINT)
    {
        let scope =
            IssuingDistributionPoint::from_der(extension.extn_value.as_bytes()).map_err(failed)?;
        if scope.indirect_crl || scope.only_some_reasons.is_some() {
            return Err("the list covers only some certificates or reasons".into());
        }
        if scope.only_contains_attribute_certs
            || (scope.only_contains_ca_certs && !cert.is_ca())
            || (scope.only_contains_user_certs && cert.is_ca())
        {
            return Err("the list is not about certificates of this kind".into());
        }
    }
    let serial = &cert.parsed.tbs_certificate.serial_number;
    let entry = tbs
        .revoked_certificates
        .iter()
        .flatten()
        .find(|entry| &entry.serial_number == serial);
    let revoked = entry.and_then(|entry| {
        let reason = entry
            .crl_entry_extensions
            .iter()
            .flatten()
            .find(|extension| extension.extn_id == ID_CE_CRL_REASONS)
            .and_then(|extension| CrlReason::from_der(extension.extn_value.as_bytes()).ok());
        // `removeFromCRL` lifts a hold: the certificate is good again.
        (reason != Some(CrlReason::RemoveFromCRL))
            .then(|| revoked_text(entry.revocation_date.to_date_time(), reason))
    });
    Ok(Answer {
        revoked,
        until: until(Some(next_update), now),
    })
}

// ---------------------------------------------------------------------
// Asking
// ---------------------------------------------------------------------

fn fetch_error(error: CryptoError) -> String {
    match error {
        CryptoError::Unsupported(_) => "this build cannot reach it".into(),
        other => other.to_string(),
    }
}

/// Whether the certificate names where its revocation can be asked.
pub(crate) fn has_source(cert: &Cert) -> bool {
    !ocsp_urls(cert).is_empty() || !crl_urls(cert).is_empty()
}

/// What the issuer says of one certificate, `(Good, until)`, or why nobody
/// could say.
fn ask(
    link: &Link,
    keys: &dyn KeyLookup,
    cache: &Cache,
    now: i64,
) -> Result<Option<Answer>, Vec<String>> {
    let cert = &link.cert;
    let (ocsp, crl) = (ocsp_urls(cert), crl_urls(cert));
    if ocsp.is_empty() && crl.is_empty() {
        return Ok(None);
    }
    let mut problems = Vec::new();
    if !ocsp.is_empty() {
        match ocsp_request(cert, &link.issuer) {
            Ok(request) => {
                for url in &ocsp {
                    let answered = keys
                        .fetch(Fetch::Ocsp {
                            url,
                            request: &request,
                        })
                        .map_err(fetch_error)
                        .and_then(|bytes| ocsp_answer(&bytes, cert, &link.issuer, now));
                    match answered {
                        Ok(answer) => return Ok(Some(answer)),
                        Err(reason) => problems.push(format!("{url}: {reason}")),
                    }
                }
            }
            Err(reason) => problems.push(reason),
        }
    }
    for url in &crl {
        let kept = cache.document(url, now).filter(|bytes| !bytes.is_empty());
        let fetched = match kept {
            Some(bytes) => Ok(bytes),
            None => keys.fetch(Fetch::Crl { url }).map_err(fetch_error),
        };
        match fetched.and_then(|bytes| {
            crl_answer(&bytes, cert, &link.issuer, now).map(|answer| (bytes, answer))
        }) {
            Ok((bytes, answer)) => {
                cache.remember_document(url, bytes, answer.until, now);
                return Ok(Some(answer));
            }
            Err(reason) => problems.push(format!("{url}: {reason}")),
        }
    }
    Err(problems)
}

/// What the issuers say of every certificate in `links`. A revoked one
/// decides; otherwise one that could not be checked makes the verdict
/// [`Revocation::Unknown`].
pub(crate) fn check(links: &[Link], keys: &dyn KeyLookup, cache: &Cache, now: i64) -> Revocation {
    let mut unknown = Vec::new();
    for (index, link) in links.iter().enumerate() {
        let label = if index == 0 {
            "the certificate".to_owned()
        } else {
            format!("the certificate of {}", link.cert.summary().name)
        };
        match check_one(link, keys, cache, now) {
            Revocation::Good => {}
            Revocation::Revoked(text) => return Revocation::Revoked(format!("{label} {text}")),
            Revocation::Unknown(text) => unknown.push(format!("{label}: {text}")),
        }
    }
    if unknown.is_empty() {
        Revocation::Good
    } else {
        Revocation::Unknown(unknown.join("; "))
    }
}

fn check_one(link: &Link, keys: &dyn KeyLookup, cache: &Cache, now: i64) -> Revocation {
    let key = link.cert.fingerprint();
    if let Some(verdict) = cache.verdict(&key, now) {
        return verdict;
    }
    let (verdict, until) = match ask(link, keys, cache, now) {
        Ok(None) => return Revocation::Good,
        Ok(Some(Answer {
            revoked: None,
            until,
        })) => (Revocation::Good, until),
        Ok(Some(Answer {
            revoked: Some(text),
            until,
        })) => (Revocation::Revoked(text), until),
        Err(problems) => (
            Revocation::Unknown(format!("it could not be checked: {}", problems.join("; "))),
            now.saturating_add(RETRY_AFTER),
        ),
    };
    cache.remember_verdict(key, verdict.clone(), until, now);
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_next_update_is_good_for_an_hour_and_nothing_is_kept_for_long() {
        assert_eq!(until(None, 1000), 1000 + NO_NEXT_UPDATE);
        assert_eq!(until(Some(1500), 1000), 1500);
        assert_eq!(until(Some(i64::MAX), 1000), 1000 + LONGEST_KEPT);
    }

    #[test]
    fn the_cache_forgets_what_expired() {
        let cache = Cache::new(Arc::new(fluxmail_engine::SystemClock));
        cache.remember_verdict("A".into(), Revocation::Good, 100, 0);
        assert_eq!(cache.verdict("A", 50), Some(Revocation::Good));
        assert_eq!(cache.verdict("A", 100), None);
        cache.remember_failure("http://ca.example/crl", 0);
        assert_eq!(
            cache.document("http://ca.example/crl", 10),
            Some(Vec::new())
        );
        assert_eq!(cache.document("http://ca.example/crl", RETRY_AFTER), None);
    }
}
