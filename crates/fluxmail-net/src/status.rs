//! Whether the issuer of a certificate revoked it, for a caller that fetches
//! the documents itself: the OCSP responder a certificate names (RFC 6960)
//! and the certificate revocation lists it points to (RFC 5280 section 5).
//!
//! [`ocsp_urls`] and [`crl_urls`] say where to ask; [`ocsp_request`] makes
//! what to send; [`ocsp_status`] and [`crl_status`] judge what came back:
//! its signature, its freshness, that it is about this certificate. The
//! judgement is the one TLS connections use for stapled responses and
//! fetched lists, so a document that cannot be used says [`Status::Unknown`]
//! and never fails the certificate.
//!
//! The chain must have been verified before anything is fetched: only then
//! are the URLs in it worth asking.

use ring::digest;
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, TrustAnchor};
use x509_cert::Certificate;
use x509_cert::crl::CertificateList;
use x509_cert::der::asn1::{Null, ObjectIdentifier, OctetString};
use x509_cert::der::{Decode, Encode};
use x509_cert::ext::pkix::{
    AuthorityInfoAccessSyntax, CrlReason, IssuingDistributionPoint, name::GeneralName,
};
use x509_cert::spki::AlgorithmIdentifierOwned;
use x509_ocsp::{CertId, OcspRequest, Request, TbsRequest, Version};

use crate::ocsp::{self, Issuer, Stapled};
use crate::revocation;

/// How much a list's clock may differ from ours.
const SKEW: i64 = 300;

/// `id-ad-ocsp`.
const AD_OCSP: &str = "1.3.6.1.5.5.7.48.1";
/// `id-ce-reasonCode`.
const CE_REASON_CODE: &str = "2.5.29.21";
/// `id-ce-issuingDistributionPoint`.
const CE_ISSUING_DISTRIBUTION_POINT: &str = "2.5.29.28";
/// SHA-1, which names the issuer in a request: every responder answers it.
const SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");

/// What the issuer says about a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The issuer vouches that the certificate is not revoked.
    Good,
    /// The issuer revoked the certificate.
    Revoked,
    /// The document says nothing usable; why.
    Unknown(String),
}

impl From<Stapled> for Status {
    fn from(stapled: Stapled) -> Self {
        match stapled {
            Stapled::Good => Self::Good,
            Stapled::Revoked => Self::Revoked,
            Stapled::Unusable(why) => Self::Unknown(why),
        }
    }
}

fn algorithms() -> WebPkiSupportedAlgorithms {
    rustls::crypto::ring::default_provider().signature_verification_algorithms
}

fn no_issuer() -> String {
    "the issuer is neither sent nor a trust anchor".to_owned()
}

/// The `http://` and `https://` URLs of the OCSP responders the certificate
/// `leaf` (DER) names.
pub fn ocsp_urls(leaf: &[u8]) -> Vec<String> {
    let Ok(certificate) = Certificate::from_der(leaf) else {
        return Vec::new();
    };
    let Ok(Some((_, access))) = certificate
        .tbs_certificate
        .get::<AuthorityInfoAccessSyntax>()
    else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for description in access.0 {
        if description.access_method.to_string() != AD_OCSP {
            continue;
        }
        if let GeneralName::UniformResourceIdentifier(uri) = description.access_location {
            let uri = uri.to_string();
            if is_web_url(&uri) && !urls.contains(&uri) {
                urls.push(uri);
            }
        }
    }
    urls
}

fn is_web_url(url: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// The `http://` URLs of the revocation lists the certificate `leaf` (DER)
/// names.
pub fn crl_urls(leaf: &[u8]) -> Vec<String> {
    revocation::list_urls(leaf)
}

/// The DER of an OCSP request (RFC 6960 section 4.1) about `leaf`, whose
/// issuer is among `intermediates` or `roots`.
///
/// # Errors
///
/// The certificate cannot be read, or its issuer is neither sent nor a
/// trust anchor.
pub fn ocsp_request(
    leaf: &[u8],
    intermediates: &[CertificateDer<'_>],
    roots: &[TrustAnchor<'_>],
) -> Result<Vec<u8>, String> {
    let certificate = Certificate::from_der(leaf).map_err(|error| error.to_string())?;
    let issuer = Issuer::of(leaf, intermediates, roots).ok_or_else(no_issuer)?;
    let name = certificate
        .tbs_certificate
        .issuer
        .to_der()
        .map_err(|error| error.to_string())?;
    let hash = |bytes: &[u8]| {
        OctetString::new(
            digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, bytes)
                .as_ref()
                .to_vec(),
        )
        .map_err(|error| error.to_string())
    };
    OcspRequest {
        tbs_request: TbsRequest {
            version: Version::V1,
            requestor_name: None,
            request_list: vec![Request {
                req_cert: CertId {
                    hash_algorithm: AlgorithmIdentifierOwned {
                        oid: SHA1,
                        parameters: Some(Null.into()),
                    },
                    issuer_name_hash: hash(&name)?,
                    issuer_key_hash: hash(&issuer.key)?,
                    serial_number: certificate.tbs_certificate.serial_number,
                },
                single_request_extensions: None,
            }],
            request_extensions: None,
        },
        optional_signature: None,
    }
    .to_der()
    .map_err(|error| error.to_string())
}

/// What the OCSP `response` says about `leaf` at `now` (Unix seconds).
pub fn ocsp_status(
    response: &[u8],
    leaf: &[u8],
    intermediates: &[CertificateDer<'_>],
    roots: &[TrustAnchor<'_>],
    now: i64,
) -> Status {
    match Issuer::of(leaf, intermediates, roots) {
        Some(issuer) => ocsp::check(response, leaf, &issuer, now, &algorithms()).into(),
        None => Status::Unknown(no_issuer()),
    }
}

/// What the revocation list `list` (DER) says about `leaf` at `now` (Unix
/// seconds).
pub fn crl_status(
    list: &[u8],
    leaf: &[u8],
    intermediates: &[CertificateDer<'_>],
    roots: &[TrustAnchor<'_>],
    now: i64,
) -> Status {
    let Some(issuer) = Issuer::of(leaf, intermediates, roots) else {
        return Status::Unknown(no_issuer());
    };
    match read_list(list, leaf, &issuer, now) {
        Ok(status) => status,
        Err(why) => Status::Unknown(why),
    }
}

fn read_list(list: &[u8], leaf: &[u8], issuer: &Issuer, now: i64) -> Result<Status, String> {
    let failed = |error: x509_cert::der::Error| error.to_string();
    let certificate = Certificate::from_der(leaf).map_err(failed)?;
    let list = CertificateList::from_der(list)
        .map_err(|error| format!("it is not a revocation list: {error}"))?;
    let tbs = &list.tbs_cert_list;
    if tbs.issuer != certificate.tbs_certificate.issuer {
        return Err("the list is not the issuer's".to_owned());
    }
    let message = tbs.to_der().map_err(failed)?;
    let algorithm = list.signature_algorithm.to_der().map_err(failed)?;
    if !ocsp::verified(
        &issuer.key,
        &algorithm,
        &message,
        list.signature.raw_bytes(),
        &algorithms(),
    ) {
        return Err("the list has a bad signature".to_owned());
    }
    let seconds = |time: x509_cert::time::Time| {
        i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
    };
    if seconds(tbs.this_update) > now.saturating_add(SKEW) {
        return Err("the list is from the future".to_owned());
    }
    let next_update = tbs
        .next_update
        .map(seconds)
        .ok_or_else(|| "the list says nothing of when it is replaced".to_owned())?;
    if next_update < now {
        return Err("the list is out of date".to_owned());
    }
    for extension in tbs.crl_extensions.iter().flatten() {
        let id = extension.extn_id.to_string();
        if id == CE_ISSUING_DISTRIBUTION_POINT {
            let scope = IssuingDistributionPoint::from_der(extension.extn_value.as_bytes())
                .map_err(failed)?;
            if scope.indirect_crl
                || scope.only_some_reasons.is_some()
                || scope.only_contains_ca_certs
                || scope.only_contains_attribute_certs
            {
                return Err("the list covers only some certificates or reasons".to_owned());
            }
        } else if extension.critical {
            return Err(format!("the list has a critical extension ({id}) not read"));
        }
    }
    let serial = &certificate.tbs_certificate.serial_number;
    let entry = tbs
        .revoked_certificates
        .iter()
        .flatten()
        .find(|entry| &entry.serial_number == serial);
    let Some(entry) = entry else {
        return Ok(Status::Good);
    };
    let reason = entry
        .crl_entry_extensions
        .iter()
        .flatten()
        .find(|extension| extension.extn_id.to_string() == CE_REASON_CODE)
        .and_then(|extension| CrlReason::from_der(extension.extn_value.as_bytes()).ok());
    // `removeFromCRL` lifts a hold: the certificate is good again.
    Ok(if reason == Some(CrlReason::RemoveFromCRL) {
        Status::Good
    } else {
        Status::Revoked
    })
}

#[cfg(test)]
mod tests {
    use rcgen::{
        BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
        IsCa, Issuer as Signer, KeyIdMethod, KeyPair, KeyUsagePurpose, RevocationReason,
        RevokedCertParams, SerialNumber, date_time_ymd,
    };
    use x509_ocsp::CertStatus;

    use super::*;
    use crate::ocsp::tests::{Reply, pki, revoked, staple};

    const NOW: i64 = 1_800_000_000;

    fn anchor(der: &[u8]) -> TrustAnchor<'static> {
        let mut store = rustls::RootCertStore::empty();
        store.add(CertificateDer::from(der.to_vec())).unwrap();
        store.roots.remove(0)
    }

    #[test]
    fn the_request_names_the_certificate_and_its_issuer() {
        let pki = pki();
        let request = ocsp_request(&pki.leaf.der, &[], &[anchor(&pki.ca.der)]).unwrap();
        let request = OcspRequest::from_der(&request).unwrap();
        let single = request.tbs_request.request_list.first().unwrap();
        let leaf = Certificate::from_der(&pki.leaf.der).unwrap();
        assert_eq!(
            single.req_cert.serial_number,
            leaf.tbs_certificate.serial_number
        );
        assert_eq!(single.req_cert.hash_algorithm.oid, SHA1);
        let missing = ocsp_request(&pki.leaf.der, &[], &[]).unwrap_err();
        assert!(missing.contains("issuer"), "{missing}");
    }

    #[test]
    fn a_response_to_the_request_is_judged_as_the_issuers_word() {
        let pki = pki();
        let roots = [anchor(&pki.ca.der)];
        let good = staple(&pki.leaf, &pki.ca, &Reply::good(&pki.ca));
        assert_eq!(
            ocsp_status(&good, &pki.leaf.der, &[], &roots, NOW),
            Status::Good
        );
        let revoked = staple(
            &pki.leaf,
            &pki.ca,
            &Reply {
                status: revoked(NOW - 86_400),
                ..Reply::good(&pki.ca)
            },
        );
        assert_eq!(
            ocsp_status(&revoked, &pki.leaf.der, &[], &roots, NOW),
            Status::Revoked
        );
        let forged = staple(
            &pki.leaf,
            &pki.ca,
            &Reply {
                status: CertStatus::good(),
                forged_by: Some(&pki.leaf),
                ..Reply::good(&pki.ca)
            },
        );
        assert!(matches!(
            ocsp_status(&forged, &pki.leaf.der, &[], &roots, NOW),
            Status::Unknown(why) if why.contains("bad signature")
        ));
        assert!(matches!(
            ocsp_status(&good, &pki.leaf.der, &[], &[], NOW),
            Status::Unknown(why) if why.contains("issuer")
        ));
    }

    struct Listed {
        ca: Vec<u8>,
        leaf: Vec<u8>,
        list: Vec<u8>,
    }

    /// A CA, a leaf that names `url` as its list, and the CA's list, which
    /// revokes the leaf when `revoked` and runs until the year `until`.
    fn listed(url: &str, revoked: bool, until: i32) -> Listed {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Signer::new(ca_params, &ca_key);
        let leaf_key = KeyPair::generate().unwrap();
        let mut leaf_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        leaf_params.serial_number = Some(SerialNumber::from(4242u64));
        leaf_params.crl_distribution_points = vec![CrlDistributionPoint {
            uris: vec![url.to_owned()],
        }];
        let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
        let list = CertificateRevocationListParams {
            this_update: date_time_ymd(2020, 1, 1),
            next_update: date_time_ymd(until, 1, 1),
            crl_number: SerialNumber::from(1u64),
            issuing_distribution_point: None,
            revoked_certs: if revoked {
                vec![RevokedCertParams {
                    serial_number: SerialNumber::from(4242u64),
                    revocation_time: date_time_ymd(2024, 1, 1),
                    reason_code: Some(RevocationReason::KeyCompromise),
                    invalidity_date: None,
                }]
            } else {
                Vec::new()
            },
            key_identifier_method: KeyIdMethod::Sha256,
        }
        .signed_by(&issuer)
        .unwrap();
        Listed {
            ca: ca.der().to_vec(),
            leaf: leaf.der().to_vec(),
            list: list.der().to_vec(),
        }
    }

    #[test]
    fn a_list_revokes_the_certificate_it_names() {
        let revoked = listed("http://crl.example/ca.crl", true, 4000);
        let roots = [anchor(&revoked.ca)];
        assert_eq!(
            crl_urls(&revoked.leaf),
            ["http://crl.example/ca.crl".to_owned()]
        );
        assert_eq!(
            crl_status(&revoked.list, &revoked.leaf, &[], &roots, NOW),
            Status::Revoked
        );
        let clean = listed("http://crl.example/ca.crl", false, 4000);
        let roots = [anchor(&clean.ca)];
        assert_eq!(
            crl_status(&clean.list, &clean.leaf, &[], &roots, NOW),
            Status::Good
        );
    }

    #[test]
    fn a_list_that_cannot_be_trusted_says_nothing() {
        let one = listed("http://crl.example/ca.crl", true, 4000);
        let other = listed("http://crl.example/ca.crl", true, 4000);
        let roots = [anchor(&one.ca)];
        // Another authority's list: the issuer name matches (rcgen names every
        // CA alike) but the signature does not.
        assert!(matches!(
            crl_status(&other.list, &one.leaf, &[], &roots, NOW),
            Status::Unknown(why) if why.contains("bad signature")
        ));
        assert!(matches!(
            crl_status(b"junk", &one.leaf, &[], &roots, NOW),
            Status::Unknown(why) if why.contains("not a revocation list")
        ));
        // After its `nextUpdate` a list is no evidence.
        let expired = listed("http://crl.example/ca.crl", true, 2021);
        let roots = [anchor(&expired.ca)];
        assert!(matches!(
            crl_status(&expired.list, &expired.leaf, &[], &roots, NOW),
            Status::Unknown(why) if why.contains("out of date")
        ));
    }

    #[test]
    fn an_ocsp_url_comes_from_the_authority_information_access() {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let issuer = Signer::new(ca_params.clone(), &ca_key);
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.custom_extensions = vec![rcgen::CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 1],
            // AuthorityInfoAccess: one OCSP access description.
            access_description("http://ocsp.example/answer"),
        )];
        let leaf = params.signed_by(&key, &issuer).unwrap();
        assert_eq!(
            ocsp_urls(leaf.der()),
            ["http://ocsp.example/answer".to_owned()]
        );
        assert!(ocsp_urls(b"junk").is_empty());
    }

    /// DER of `AuthorityInfoAccessSyntax` with one `id-ad-ocsp` entry.
    fn access_description(url: &str) -> Vec<u8> {
        let location = [&[0x86, u8::try_from(url.len()).unwrap()], url.as_bytes()].concat();
        let oid = [0x06, 0x08, 0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01];
        let entry = [oid.as_slice(), &location].concat();
        let entry = [
            &[0x30, u8::try_from(entry.len()).unwrap()],
            entry.as_slice(),
        ]
        .concat();
        [
            &[0x30, u8::try_from(entry.len()).unwrap()],
            entry.as_slice(),
        ]
        .concat()
    }
}
