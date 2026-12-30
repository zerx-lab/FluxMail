//! Reading the OCSP response a server staples to its handshake (RFC 6066,
//! RFC 6960): whose certificate it speaks of, who signed it, whether it is
//! current, and what it says.
//!
//! A stapled response only ever adds information: one that cannot be used
//! (unsigned by the issuer, stale, about another certificate) is reported as
//! unusable and the connection decides by the other evidence.

use ring::digest;
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, TrustAnchor};
use x509_cert::Certificate;
use x509_cert::der::{Decode, Encode, Header, Length, Reader, SliceReader, Tag};
use x509_cert::ext::pkix::ExtendedKeyUsage;
use x509_cert::name::Name;
use x509_cert::spki::SubjectPublicKeyInfoOwned;
use x509_ocsp::{
    BasicOcspResponse, CertId, CertStatus, OcspResponse, OcspResponseStatus, ResponderId,
    SingleResponse,
};

/// How much a response's clock may differ from ours.
const SKEW: i64 = 300;

/// How long a response without `nextUpdate` counts, from `thisUpdate`.
const OPEN_ENDED_LIFETIME: i64 = 7 * 24 * 3600;

/// `id-pkix-ocsp-basic`.
const OCSP_BASIC: &str = "1.3.6.1.5.5.7.48.1.1";

/// `id-kp-OCSPSigning`.
const OCSP_SIGNING: &str = "1.3.6.1.5.5.7.3.9";

/// What a stapled response says about a certificate.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stapled {
    /// The issuer vouches that the certificate is not revoked.
    Good,
    /// The issuer revoked the certificate.
    Revoked,
    /// The response says nothing usable; why.
    Unusable(String),
}

/// Who issued the certificate a response speaks of: its name and key.
pub(crate) struct Issuer {
    pub(crate) subject: Name,
    /// The bits of its `subjectPublicKey`.
    pub(crate) key: Vec<u8>,
}

impl Issuer {
    pub(crate) fn from_certificate(der: &[u8]) -> Option<Self> {
        let certificate = Certificate::from_der(der).ok()?;
        Some(Self {
            subject: certificate.tbs_certificate.subject.clone(),
            key: key_bytes(&certificate).to_vec(),
        })
    }

    /// A trust anchor, whose fields hold what is inside the DER sequences.
    pub(crate) fn from_anchor(anchor: &TrustAnchor<'_>) -> Option<Self> {
        let subject = Name::from_der(&sequence(anchor.subject.as_ref())?).ok()?;
        let info = SubjectPublicKeyInfoOwned::from_der(&sequence(
            anchor.subject_public_key_info.as_ref(),
        )?)
        .ok()?;
        Some(Self {
            subject,
            key: info.subject_public_key.raw_bytes().to_vec(),
        })
    }

    /// The issuer of `leaf`: a certificate among `intermediates` or one of
    /// the trust anchors `roots`. The chain has verified, so the name
    /// suffices.
    pub(crate) fn of(
        leaf: &[u8],
        intermediates: &[CertificateDer<'_>],
        roots: &[TrustAnchor<'_>],
    ) -> Option<Self> {
        let leaf = Certificate::from_der(leaf).ok()?;
        let wanted = &leaf.tbs_certificate.issuer;
        intermediates
            .iter()
            .filter_map(|der| Self::from_certificate(der.as_ref()))
            .find(|issuer| &issuer.subject == wanted)
            .or_else(|| {
                roots
                    .iter()
                    .filter_map(Self::from_anchor)
                    .find(|issuer| &issuer.subject == wanted)
            })
    }
}

fn key_bytes(certificate: &Certificate) -> &[u8] {
    certificate
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .raw_bytes()
}

/// A DER `SEQUENCE` around `contents`.
fn sequence(contents: &[u8]) -> Option<Vec<u8>> {
    let length = Length::try_from(contents.len()).ok()?;
    let mut out = Header::new(Tag::Sequence, length).ok()?.to_der().ok()?;
    out.extend_from_slice(contents);
    Some(out)
}

/// Reads the stapled `response` about `leaf`, which `issuer` issued, at
/// `now` (Unix seconds).
pub(crate) fn check(
    response: &[u8],
    leaf: &[u8],
    issuer: &Issuer,
    now: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Stapled {
    match read(response, leaf, issuer, now, algorithms) {
        Ok(status) => status,
        Err(why) => Stapled::Unusable(why),
    }
}

fn read(
    response: &[u8],
    leaf: &[u8],
    issuer: &Issuer,
    now: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<Stapled, String> {
    let malformed = |what: &str| format!("the stapled OCSP response is malformed ({what})");
    let leaf = Certificate::from_der(leaf).map_err(|_| malformed("leaf certificate"))?;
    let outer = OcspResponse::from_der(response).map_err(|_| malformed("envelope"))?;
    if outer.response_status != OcspResponseStatus::Successful {
        return Err(format!(
            "the stapled OCSP response is a refusal ({:?})",
            outer.response_status
        ));
    }
    let bytes = outer
        .response_bytes
        .ok_or_else(|| malformed("no response bytes"))?;
    if bytes.response_type.to_string() != OCSP_BASIC {
        return Err("the stapled OCSP response is not a basic response".to_owned());
    }
    let basic = BasicOcspResponse::from_der(bytes.response.as_bytes())
        .map_err(|_| malformed("basic response"))?;

    let single = basic
        .tbs_response_data
        .responses
        .iter()
        .find(|single| names(&single.cert_id, &leaf, issuer))
        .ok_or_else(|| "the stapled OCSP response is about another certificate".to_owned())?;

    check_signature(&basic, issuer, now, algorithms)?;
    check_times(single, now)?;
    Ok(match single.cert_status {
        CertStatus::Good(_) => Stapled::Good,
        CertStatus::Revoked(_) => Stapled::Revoked,
        CertStatus::Unknown(_) => {
            Stapled::Unusable("the OCSP responder does not know the certificate".to_owned())
        }
    })
}

/// Whether `id` is the id of `leaf` as issued by `issuer`.
fn names(id: &CertId, leaf: &Certificate, issuer: &Issuer) -> bool {
    if id.serial_number != leaf.tbs_certificate.serial_number {
        return false;
    }
    let algorithm = match id.hash_algorithm.oid.to_string().as_str() {
        "1.3.14.3.2.26" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        "2.16.840.1.101.3.4.2.1" => &digest::SHA256,
        "2.16.840.1.101.3.4.2.2" => &digest::SHA384,
        "2.16.840.1.101.3.4.2.3" => &digest::SHA512,
        _ => return false,
    };
    let Ok(name) = leaf.tbs_certificate.issuer.to_der() else {
        return false;
    };
    digest::digest(algorithm, &name).as_ref() == id.issuer_name_hash.as_bytes()
        && digest::digest(algorithm, &issuer.key).as_ref() == id.issuer_key_hash.as_bytes()
}

/// The response is signed by the issuer or by a responder the issuer
/// delegated to.
fn check_signature(
    basic: &BasicOcspResponse,
    issuer: &Issuer,
    now: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<(), String> {
    let message = basic
        .tbs_response_data
        .to_der()
        .map_err(|_| "the stapled OCSP response cannot be re-encoded".to_owned())?;
    let algorithm = basic
        .signature_algorithm
        .to_der()
        .map_err(|_| "the stapled OCSP signature algorithm is unreadable".to_owned())?;
    let signature = basic.signature.raw_bytes();
    let responder = &basic.tbs_response_data.responder_id;

    let key = if is_responder(responder, &issuer.subject, &issuer.key) {
        issuer.key.as_slice()
    } else {
        let delegated = basic
            .certs
            .iter()
            .flatten()
            .find(|cert| is_responder(responder, &cert.tbs_certificate.subject, key_bytes(cert)))
            .ok_or_else(|| {
                "the stapled OCSP response is signed by an unknown responder".to_owned()
            })?;
        verify_delegation(delegated, issuer, now, algorithms)?;
        key_bytes(delegated)
    };
    if verified(key, &algorithm, &message, signature, algorithms) {
        Ok(())
    } else {
        Err("the stapled OCSP response has a bad signature".to_owned())
    }
}

/// Whether `id` names the certificate with this `subject` and `key`.
fn is_responder(id: &ResponderId, subject: &Name, key: &[u8]) -> bool {
    match id {
        ResponderId::ByName(name) => name == subject,
        ResponderId::ByKey(hash) => {
            digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, key).as_ref() == hash.as_bytes()
        }
    }
}

/// `delegated` may sign OCSP responses for `issuer`: the issuer signed it,
/// it is valid now and its extended key usage says so.
fn verify_delegation(
    delegated: &Certificate,
    issuer: &Issuer,
    now: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<(), String> {
    let tbs = &delegated.tbs_certificate;
    let seconds = |time: &x509_cert::time::Time| {
        i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
    };
    if now < seconds(&tbs.validity.not_before) || now > seconds(&tbs.validity.not_after) {
        return Err("the OCSP responder's certificate is not valid now".to_owned());
    }
    let signing = matches!(
        tbs.get::<ExtendedKeyUsage>(),
        Ok(Some((_, usage))) if usage.0.iter().any(|oid| oid.to_string() == OCSP_SIGNING)
    );
    if !signing {
        return Err("the OCSP responder's certificate may not sign responses".to_owned());
    }
    if signed_by(delegated, &issuer.key, algorithms) {
        Ok(())
    } else {
        Err("the OCSP responder's certificate is not signed by the issuer".to_owned())
    }
}

/// Whether `certificate` carries a signature made by `key`.
pub(crate) fn signed_by(
    certificate: &Certificate,
    key: &[u8],
    algorithms: &WebPkiSupportedAlgorithms,
) -> bool {
    let (Ok(message), Ok(algorithm)) = (
        certificate.tbs_certificate.to_der(),
        certificate.signature_algorithm.to_der(),
    ) else {
        return false;
    };
    verified(
        key,
        &algorithm,
        &message,
        certificate.signature.raw_bytes(),
        algorithms,
    )
}

/// Whether `signature` over `message` is made by `key` with the algorithm
/// whose DER `AlgorithmIdentifier` is `algorithm`.
pub(crate) fn verified(
    key: &[u8],
    algorithm: &[u8],
    message: &[u8],
    signature: &[u8],
    algorithms: &WebPkiSupportedAlgorithms,
) -> bool {
    let Some(algorithm) = contents(algorithm) else {
        return false;
    };
    algorithms.all.iter().any(|candidate| {
        candidate.signature_alg_id().as_ref() == algorithm
            && candidate.verify_signature(key, message, signature).is_ok()
    })
}

/// What is inside a DER `SEQUENCE`: how rustls writes an algorithm
/// identifier, without the outer tag and length.
pub(crate) fn contents(sequence: &[u8]) -> Option<&[u8]> {
    let mut reader = SliceReader::new(sequence).ok()?;
    Header::decode(&mut reader).ok()?;
    let rest = usize::try_from(reader.remaining_len()).ok()?;
    sequence.get(sequence.len().checked_sub(rest)?..)
}

fn check_times(single: &SingleResponse, now: i64) -> Result<(), String> {
    let seconds =
        |time: &x509_ocsp::OcspGeneralizedTime| i64::try_from(time.0.to_unix_duration().as_secs());
    let this_update = seconds(&single.this_update)
        .map_err(|_| "the stapled OCSP response has an unreadable time".to_owned())?;
    if this_update > now + SKEW {
        return Err("the stapled OCSP response is from the future".to_owned());
    }
    let expires = match &single.next_update {
        Some(next) => seconds(next)
            .map_err(|_| "the stapled OCSP response has an unreadable time".to_owned())?,
        None => this_update + OPEN_ENDED_LIFETIME,
    };
    if expires + SKEW < now {
        return Err("the stapled OCSP response is out of date".to_owned());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer as Signer,
        KeyPair, SerialNumber,
    };
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
    use rustls::RootCertStore;
    use x509_cert::der::asn1::{BitString, GeneralizedTime, Null, ObjectIdentifier, OctetString};
    use x509_cert::spki::AlgorithmIdentifierOwned;
    use x509_ocsp::{OcspGeneralizedTime, ResponseData, RevokedInfo, Version};

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn time(seconds: i64) -> OcspGeneralizedTime {
        let seconds = u64::try_from(seconds).unwrap();
        OcspGeneralizedTime(
            GeneralizedTime::from_unix_duration(Duration::from_secs(seconds)).unwrap(),
        )
    }

    fn algorithms() -> WebPkiSupportedAlgorithms {
        rustls::crypto::ring::default_provider().signature_verification_algorithms
    }

    /// The status of a certificate revoked at `at` (Unix seconds).
    pub(crate) fn revoked(at: i64) -> CertStatus {
        CertStatus::revoked(RevokedInfo {
            revocation_time: time(at),
            revocation_reason: None,
        })
    }

    pub(crate) struct Party {
        pub(crate) der: Vec<u8>,
        pub(crate) key_der: Vec<u8>,
    }

    /// A CA, two ordinary leaves, a delegated responder and a certificate
    /// that is not allowed to answer.
    pub(crate) struct Pki {
        pub(crate) ca: Party,
        pub(crate) leaf: Party,
        pub(crate) other: Party,
        pub(crate) responder: Party,
        pub(crate) plain: Party,
    }

    pub(crate) fn pki() -> Pki {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Signer::new(ca_params, &ca_key);
        let issue = |serial: u64, usage: Vec<ExtendedKeyUsagePurpose>| {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
            params.serial_number = Some(SerialNumber::from(serial));
            params.extended_key_usages = usage;
            let certificate = params.signed_by(&key, &issuer).unwrap();
            Party {
                der: certificate.der().to_vec(),
                key_der: key.serialize_der(),
            }
        };
        Pki {
            leaf: issue(1, Vec::new()),
            other: issue(2, Vec::new()),
            responder: issue(3, vec![ExtendedKeyUsagePurpose::OcspSigning]),
            plain: issue(4, Vec::new()),
            ca: Party {
                der: ca.der().to_vec(),
                key_der: ca_key.serialize_der(),
            },
        }
    }

    pub(crate) struct Reply<'a> {
        pub(crate) status: CertStatus,
        pub(crate) this_update: i64,
        pub(crate) next_update: Option<i64>,
        /// Whose key the response names as its signer.
        pub(crate) signer: &'a Party,
        /// Whether the signer's certificate travels with the response.
        pub(crate) delegated: bool,
        /// Signs with this key instead of the signer's.
        pub(crate) forged_by: Option<&'a Party>,
    }

    impl<'a> Reply<'a> {
        pub(crate) fn good(signer: &'a Party) -> Self {
            Self {
                status: CertStatus::good(),
                this_update: NOW - 60,
                next_update: Some(NOW + 3600),
                signer,
                delegated: false,
                forged_by: None,
            }
        }
    }

    fn sign(key_der: &[u8], message: &[u8]) -> Vec<u8> {
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, key_der, &rng).unwrap();
        key.sign(&rng, message).unwrap().as_ref().to_vec()
    }

    /// The DER of a successful OCSP response about `about`, issued by `issuer`.
    pub(crate) fn staple(about: &Party, issuer: &Party, reply: &Reply<'_>) -> Vec<u8> {
        let about = Certificate::from_der(&about.der).unwrap();
        let issuer = Certificate::from_der(&issuer.der).unwrap();
        let signer = Certificate::from_der(&reply.signer.der).unwrap();
        let hash = |algorithm, bytes: &[u8]| {
            OctetString::new(digest::digest(algorithm, bytes).as_ref().to_vec()).unwrap()
        };
        let id = CertId {
            hash_algorithm: AlgorithmIdentifierOwned {
                oid: ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1"),
                parameters: None,
            },
            issuer_name_hash: hash(
                &digest::SHA256,
                &about.tbs_certificate.issuer.to_der().unwrap(),
            ),
            issuer_key_hash: hash(&digest::SHA256, key_bytes(&issuer)),
            serial_number: about.tbs_certificate.serial_number.clone(),
        };
        let single = SingleResponse {
            cert_id: id,
            cert_status: reply.status,
            this_update: time(reply.this_update),
            next_update: reply.next_update.map(time),
            single_extensions: None,
        };
        let data = ResponseData {
            version: Version::V1,
            responder_id: ResponderId::ByKey(hash(
                &digest::SHA1_FOR_LEGACY_USE_ONLY,
                key_bytes(&signer),
            )),
            produced_at: time(NOW),
            responses: vec![single],
            response_extensions: None,
        };
        let key = reply.forged_by.unwrap_or(reply.signer);
        let signature = sign(&key.key_der, &data.to_der().unwrap());
        let basic = BasicOcspResponse {
            tbs_response_data: data,
            signature_algorithm: AlgorithmIdentifierOwned {
                oid: ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2"),
                parameters: None,
            },
            signature: BitString::from_bytes(&signature).unwrap(),
            certs: reply.delegated.then(|| vec![signer]),
        };
        OcspResponse::successful(basic).unwrap().to_der().unwrap()
    }

    fn verdict(response: &[u8], pki: &Pki) -> Stapled {
        let issuer = Issuer::from_certificate(&pki.ca.der).unwrap();
        check(response, &pki.leaf.der, &issuer, NOW, &algorithms())
    }

    #[test]
    fn the_issuer_is_found_among_the_sent_certificates_or_the_trust_anchors() {
        let pki = pki();
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(pki.ca.der.clone())).unwrap();
        let anchored = Issuer::of(&pki.leaf.der, &[], &roots.roots).unwrap();
        let sent = [CertificateDer::from(pki.ca.der.clone())];
        let sent = Issuer::of(&pki.leaf.der, &sent, &[]).unwrap();
        assert_eq!(anchored.key, sent.key);
        assert_eq!(anchored.subject, sent.subject);
        assert!(Issuer::of(&pki.leaf.der, &[], &[]).is_none());

        let good = staple(&pki.leaf, &pki.ca, &Reply::good(&pki.ca));
        assert_eq!(
            check(&good, &pki.leaf.der, &anchored, NOW, &algorithms()),
            Stapled::Good
        );
    }

    fn unusable(stapled: Stapled) -> String {
        match stapled {
            Stapled::Unusable(why) => why,
            other => panic!("expected an unusable response, got {other:?}"),
        }
    }

    #[test]
    fn a_response_from_the_issuer_says_good_or_revoked() {
        let pki = pki();
        let good = staple(&pki.leaf, &pki.ca, &Reply::good(&pki.ca));
        assert_eq!(verdict(&good, &pki), Stapled::Good);
        let revoked = staple(
            &pki.leaf,
            &pki.ca,
            &Reply {
                status: CertStatus::revoked(RevokedInfo {
                    revocation_time: time(NOW - 86_400),
                    revocation_reason: None,
                }),
                ..Reply::good(&pki.ca)
            },
        );
        assert_eq!(verdict(&revoked, &pki), Stapled::Revoked);
    }

    #[test]
    fn a_responder_the_issuer_delegated_to_may_answer() {
        let pki = pki();
        let reply = Reply {
            delegated: true,
            ..Reply::good(&pki.responder)
        };
        assert_eq!(
            verdict(&staple(&pki.leaf, &pki.ca, &reply), &pki),
            Stapled::Good
        );

        // Not allowed to sign OCSP responses.
        let reply = Reply {
            delegated: true,
            ..Reply::good(&pki.plain)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &reply), &pki));
        assert!(why.contains("may not sign"), "{why}");

        // Its certificate was not sent.
        let why = unusable(verdict(
            &staple(&pki.leaf, &pki.ca, &Reply::good(&pki.responder)),
            &pki,
        ));
        assert!(why.contains("unknown responder"), "{why}");
    }

    #[test]
    fn a_response_not_signed_by_the_named_signer_is_not_used() {
        let pki = pki();
        let reply = Reply {
            forged_by: Some(&pki.leaf),
            ..Reply::good(&pki.ca)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &reply), &pki));
        assert!(why.contains("bad signature"), "{why}");
    }

    #[test]
    fn stale_future_foreign_and_unknown_responses_are_not_used() {
        let pki = pki();
        let stale = Reply {
            this_update: NOW - 7200,
            next_update: Some(NOW - 3600),
            ..Reply::good(&pki.ca)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &stale), &pki));
        assert!(why.contains("out of date"), "{why}");

        let open_ended = Reply {
            this_update: NOW - 8 * 24 * 3600,
            next_update: None,
            ..Reply::good(&pki.ca)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &open_ended), &pki));
        assert!(why.contains("out of date"), "{why}");

        let future = Reply {
            this_update: NOW + 3600,
            ..Reply::good(&pki.ca)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &future), &pki));
        assert!(why.contains("future"), "{why}");

        let about_another = staple(&pki.other, &pki.ca, &Reply::good(&pki.ca));
        let why = unusable(verdict(&about_another, &pki));
        assert!(why.contains("another certificate"), "{why}");

        let unknown = Reply {
            status: CertStatus::Unknown(Null),
            ..Reply::good(&pki.ca)
        };
        let why = unusable(verdict(&staple(&pki.leaf, &pki.ca, &unknown), &pki));
        assert!(why.contains("does not know"), "{why}");
    }

    #[test]
    fn garbage_and_refusals_are_not_used() {
        let pki = pki();
        let why = unusable(verdict(b"junk", &pki));
        assert!(why.contains("malformed"), "{why}");
        let refusal = OcspResponse {
            response_status: OcspResponseStatus::TryLater,
            response_bytes: None,
        }
        .to_der()
        .unwrap();
        let why = unusable(verdict(&refusal, &pki));
        assert!(why.contains("refusal"), "{why}");
    }
}
