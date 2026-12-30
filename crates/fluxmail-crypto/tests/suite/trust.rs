//! Who a signature is trusted from: certificates made here with `rcgen`, a
//! certificate authority and the certificates it issues, against the rules
//! of S/MIME (RFC 8550 section 4.4): a signature is valid when the signer's
//! certificate chains to an authority the person added, or when the person
//! trusted that very certificate for the sender; holding a certificate, or
//! having learned it from an earlier message, trusts nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use fluxmail_crypto::Cryptography;
use fluxmail_engine::{Clock, Crypto, KeyMaterial, Protect, Unprotected};
use fluxmail_proto::{CryptoScheme, SignatureStatus};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    RevocationReason, RevokedCertParams, SanType, SerialNumber, date_time_ymd,
};

use crate::ring::{NOW, Ring, crypto, import_one, inner, public_only, stored};

const CRL_URL: &str = "http://ca.example/ca.crl";

/// A certificate authority made for a test.
struct Ca {
    params: CertificateParams,
    key: KeyPair,
    der: Vec<u8>,
    pem: String,
}

fn ca() -> Ca {
    authority("Test Mail CA", None, BasicConstraints::Unconstrained)
}

/// An authority, self-signed or issued by `parent`.
fn authority(name: &str, parent: Option<&Ca>, constraints: BasicConstraints) -> Ca {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(constraints);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.not_before = date_time_ymd(2025, 1, 1);
    params.not_after = date_time_ymd(2035, 1, 1);
    let key = KeyPair::generate().unwrap();
    let cert = match parent {
        Some(parent) => params
            .signed_by(&key, &Issuer::from_params(&parent.params, &parent.key))
            .unwrap(),
        None => params.self_signed(&key).unwrap(),
    };
    Ca {
        der: cert.der().to_vec(),
        pem: cert.pem(),
        params,
        key,
    }
}

/// The parameters of a person's certificate for `address`: usable for email
/// from 2026 to 2030.
fn leaf_params(address: &str) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, address);
    params.subject_alt_names = vec![SanType::Rfc822Name(address.to_owned().try_into().unwrap())];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::EmailProtection];
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::ContentCommitment,
    ];
    params.not_before = date_time_ymd(2026, 1, 1);
    params.not_after = date_time_ymd(2030, 1, 1);
    params.serial_number = Some(SerialNumber::from(42_u64));
    params
}

/// A certificate with its key, as the engine stores it (the issuer's
/// certificate rides along when it has one).
fn person(params: &CertificateParams, issuer: Option<&Ca>) -> KeyMaterial {
    issued(params, issuer, true)
}

fn issued(params: &CertificateParams, issuer: Option<&Ca>, with_chain: bool) -> KeyMaterial {
    let key = KeyPair::generate().unwrap();
    let (cert, chain) = match issuer {
        Some(ca) => (
            params
                .signed_by(&key, &Issuer::from_params(&ca.params, &ca.key))
                .unwrap(),
            if with_chain {
                ca.pem.clone()
            } else {
                String::new()
            },
        ),
        None => (params.self_signed(&key).unwrap(), String::new()),
    };
    let data = [cert.pem(), key.serialize_pem(), chain].concat();
    import_one(data.as_bytes(), None)
}

fn sign(signer: &KeyMaterial) -> Vec<u8> {
    let stored = stored(signer);
    crypto()
        .protect(&Protect {
            scheme: CryptoScheme::Smime,
            entity: &inner(),
            sign: Some(&stored),
            encrypt_to: &[],
            hidden_to: &[],
            inline: false,
        })
        .unwrap()
}

fn open(message: &[u8], sender: &str, ring: &Ring) -> Unprotected {
    crypto()
        .unprotect(message, Some(sender), ring)
        .unwrap()
        .expect("a signed message")
}

fn status(found: &Unprotected) -> SignatureStatus {
    found
        .security
        .signature
        .as_ref()
        .expect("a signature")
        .status
}

fn note(found: &Unprotected) -> String {
    found
        .security
        .signature
        .as_ref()
        .and_then(|signature| signature.note.clone())
        .unwrap_or_default()
}

const ALICE: &str = "alice@example.com";

#[test]
fn a_self_issued_certificate_is_never_valid_however_often_it_is_seen() {
    let mut params = leaf_params(ALICE);
    // Claiming to be an authority makes no difference: nobody trusts it.
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages.push(KeyUsagePurpose::KeyCertSign);
    let attacker = person(&params, None);
    let message = sign(&attacker);

    // The first message is untrusted, and the engine learns the certificate.
    let first = open(&message, ALICE, &Ring::new());
    assert_eq!(status(&first), SignatureStatus::Untrusted);
    assert!(!note(&first).is_empty());
    let learned = first.learned.expect("the signer's certificate is learned");

    // The second message finds it held for the sender, and still is not
    // valid: the engine trusts nothing for having stored it.
    let ring = Ring::new().held(&learned);
    let second = open(&message, ALICE, &ring);
    assert_eq!(status(&second), SignatureStatus::Untrusted);
    assert!(second.learned.is_none());
    let third = open(&sign(&attacker), ALICE, &ring);
    assert_eq!(status(&third), SignatureStatus::Untrusted);
}

#[test]
fn a_certificate_issued_by_an_added_authority_is_valid() {
    let ca = ca();
    let alice = person(&leaf_params(ALICE), Some(&ca));
    let message = sign(&alice);

    let ring = Ring::new().authority(&ca.der);
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));

    // The same message without that authority is not.
    let found = open(&message, ALICE, &Ring::new());
    assert_eq!(status(&found), SignatureStatus::Untrusted);
    assert!(note(&found).contains("authority"), "{}", note(&found));
}

#[test]
fn an_added_certificate_that_is_no_authority_vouches_only_for_itself() {
    const BOB: &str = "bob@example.com";
    let params = leaf_params(BOB);
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    let own = import_one([cert.pem(), key.serialize_pem()].concat().as_bytes(), None);
    let bob = Ca {
        der: cert.der().to_vec(),
        pem: cert.pem(),
        params,
        key,
    };
    let ring = Ring::new().authority(&bob.der);
    let found = open(&sign(&own), BOB, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));

    // Bob makes a certificate for Alice with the key of his own. His is no
    // authority's, so a file with both would import as two people's.
    let forged = issued(&leaf_params(ALICE), Some(&bob), false);
    let found = open(&sign(&forged), ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Untrusted);
}

#[test]
fn a_certificate_valid_for_another_address_is_not_valid_for_the_sender() {
    let ca = ca();
    let message = sign(&person(&leaf_params(ALICE), Some(&ca)));
    let ring = Ring::new().authority(&ca.der);
    let found = open(&message, "mallory@example.com", &ring);
    assert_eq!(status(&found), SignatureStatus::Untrusted);
    assert!(note(&found).contains(ALICE), "{}", note(&found));
}

#[test]
fn a_certificate_that_may_not_be_used_for_email_is_not_valid() {
    let ca = ca();
    let mut params = leaf_params(ALICE);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let message = sign(&person(&params, Some(&ca)));
    let found = open(&message, ALICE, &Ring::new().authority(&ca.der));
    assert_eq!(status(&found), SignatureStatus::Untrusted);
    assert!(note(&found).contains("email"), "{}", note(&found));
}

#[test]
fn a_certificate_without_extended_key_usage_may_be_used_for_email() {
    let ca = ca();
    let mut params = leaf_params(ALICE);
    params.extended_key_usages = Vec::new();
    let message = sign(&person(&params, Some(&ca)));
    let found = open(&message, ALICE, &Ring::new().authority(&ca.der));
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));
}

#[test]
fn what_the_certificate_said_when_it_signed_decides_not_what_it_says_now() {
    let ca = ca();
    let mut params = leaf_params(ALICE);
    params.not_after = date_time_ymd(2027, 1, 20);
    let alice = person(&params, Some(&ca));
    // Signed on 2027-01-15, inside the certificate's validity.
    let message = sign(&alice);
    let ring = Ring::new().authority(&ca.der);
    assert_eq!(
        status(&open(&message, ALICE, &ring)),
        SignatureStatus::Valid
    );
}

#[test]
fn a_certificate_the_person_trusts_is_valid_for_that_address_only() {
    let attacker = person(&leaf_params(ALICE), None);
    let message = sign(&attacker);
    let trusted = Ring::new().trusted(&public_only(&attacker));
    let found = open(&message, ALICE, &trusted);
    assert_eq!(status(&found), SignatureStatus::Valid);
    assert!(note(&found).contains("you trust"), "{}", note(&found));

    // Not for another address, and not another certificate for the same one.
    assert_eq!(
        status(&open(&message, "mallory@example.com", &trusted)),
        SignatureStatus::Untrusted
    );
    let other = person(&leaf_params(ALICE), None);
    assert_eq!(
        status(&open(&sign(&other), ALICE, &trusted)),
        SignatureStatus::Untrusted
    );
}

#[test]
fn a_certificate_is_trusted_to_encrypt_to_as_its_signature_would_be() {
    let ca = ca();
    let issued = person(&leaf_params(ALICE), Some(&ca)).public;
    let own_word = person(&leaf_params(ALICE), None);
    let trusted = |public: &[u8], address: &str, ring: &Ring| {
        crypto().certificate_trusted(public, address, ring).unwrap()
    };
    let authority = Ring::new().authority(&ca.der);
    assert!(trusted(&issued, ALICE, &authority));
    assert!(trusted(&issued, "Alice@Example.com", &authority));
    assert!(!trusted(&issued, "mallory@example.com", &authority));
    assert!(!trusted(&issued, ALICE, &Ring::new()));
    // A certificate that vouches for itself, held or not.
    assert!(!trusted(&own_word.public, ALICE, &authority));
    let held = Ring::new().held(&public_only(&own_word));
    assert!(!trusted(&own_word.public, ALICE, &held));
    let chosen = Ring::new().trusted(&public_only(&own_word));
    assert!(trusted(&own_word.public, ALICE, &chosen));
}

#[test]
fn a_certificate_for_key_agreement_only_receives_and_does_not_sign() {
    let mut params = leaf_params(ALICE);
    params.key_usages = vec![KeyUsagePurpose::KeyAgreement];
    let usage = crypto()
        .certificate_usage(&person(&params, None).public)
        .unwrap();
    assert!(usage.encrypt && !usage.sign);
}

/// A certificate that names a revocation list, issued by `ca`.
fn with_crl(ca: &Ca) -> KeyMaterial {
    let mut params = leaf_params(ALICE);
    params.crl_distribution_points = vec![CrlDistributionPoint {
        uris: vec![CRL_URL.to_owned()],
    }];
    person(&params, Some(ca))
}

/// The CA's revocation list: revokes `serial` when given.
fn crl(ca: &Ca, serial: Option<u64>) -> Vec<u8> {
    CertificateRevocationListParams {
        this_update: date_time_ymd(2027, 1, 1),
        next_update: date_time_ymd(2027, 3, 1),
        crl_number: SerialNumber::from(1_u64),
        issuing_distribution_point: None,
        revoked_certs: serial
            .map(|serial| RevokedCertParams {
                serial_number: SerialNumber::from(serial),
                revocation_time: date_time_ymd(2027, 1, 10),
                reason_code: Some(RevocationReason::KeyCompromise),
                invalidity_date: None,
            })
            .into_iter()
            .collect(),
        key_identifier_method: KeyIdMethod::Sha256,
    }
    .signed_by(&Issuer::from_params(&ca.params, &ca.key))
    .unwrap()
    .der()
    .to_vec()
}

#[test]
fn a_certificate_on_the_issuers_revocation_list_is_revoked() {
    let ca = ca();
    let message = sign(&with_crl(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(CRL_URL, &crl(&ca, Some(42)));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Revoked);
    assert!(note(&found).contains("revoked"), "{}", note(&found));
    assert_eq!(ring.requested(), [CRL_URL]);
}

#[test]
fn a_certificate_missing_from_the_revocation_list_is_valid() {
    let ca = ca();
    let message = sign(&with_crl(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(CRL_URL, &crl(&ca, Some(7)));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));
}

#[test]
fn a_revocation_list_signed_by_someone_else_revokes_nothing() {
    let ca = ca();
    let impostor = self::ca();
    let message = sign(&with_crl(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(CRL_URL, &crl(&impostor, Some(42)));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid);
    assert!(
        !note(&found).is_empty(),
        "the unverifiable list is mentioned"
    );
}

#[test]
fn an_unreachable_revocation_list_is_a_soft_failure_recorded_in_the_note() {
    let ca = ca();
    let message = sign(&with_crl(&ca));
    let found = open(&message, ALICE, &Ring::new().authority(&ca.der));
    assert_eq!(status(&found), SignatureStatus::Valid);
    assert!(
        note(&found).contains("could not be checked"),
        "{}",
        note(&found)
    );
}

#[test]
fn a_revoked_trust_anchor_chain_is_asked_once_per_list() {
    let ca = ca();
    let message = sign(&with_crl(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(CRL_URL, &crl(&ca, None));
    let crypto = crypto();
    for _ in 0..3 {
        let found = crypto
            .unprotect(&message, Some(ALICE), &ring)
            .unwrap()
            .unwrap();
        assert_eq!(status(&found), SignatureStatus::Valid);
    }
    // The list is good until its next update: it was fetched once.
    assert_eq!(ring.requested(), [CRL_URL]);
}

// ---------------------------------------------------------------------------
// OCSP
// ---------------------------------------------------------------------------

const OCSP_URL: &str = "http://ocsp.ca.example/";

/// DER with a short length: enough for the few bytes of an extension.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag, u8::try_from(content.len()).unwrap()];
    out.extend_from_slice(content);
    out
}

/// A certificate whose authority information access names an OCSP responder.
fn with_ocsp(ca: &Ca) -> KeyMaterial {
    // AuthorityInfoAccessSyntax: one `id-ad-ocsp` access description with
    // the responder's URL as a `uniformResourceIdentifier`.
    let method = tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01]);
    let location = tlv(0x86, OCSP_URL.as_bytes());
    let description = tlv(0x30, &[method, location].concat());
    let syntax = tlv(0x30, &description);
    let mut params = leaf_params(ALICE);
    params
        .custom_extensions
        .push(rcgen::CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 1],
            syntax,
        ));
    person(&params, Some(ca))
}

/// What a responder answers about the certificate of serial 42 issued by
/// `ca`, signed with `signer`'s key.
fn ocsp_answer(ca: &Ca, signer: &Ca, revoked: bool) -> Vec<u8> {
    use der::asn1::{BitString, Null, OctetString};
    use der::{DateTime, Decode, Encode};
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{DerSignature, SigningKey};
    use p256::pkcs8::DecodePrivateKey;
    use sha1::{Digest, Sha1};
    use spki::AlgorithmIdentifierOwned;
    use x509_cert::ext::pkix::CrlReason;
    use x509_cert::serial_number::SerialNumber as Serial;
    use x509_ocsp::{
        BasicOcspResponse, CertId, CertStatus, OcspGeneralizedTime, OcspResponse,
        OcspResponseStatus, ResponderId, ResponseBytes, ResponseData, RevokedInfo, SingleResponse,
        Version,
    };

    let issuer = x509_cert::Certificate::from_der(&ca.der).unwrap();
    let name_hash = Sha1::digest(issuer.tbs_certificate.subject.to_der().unwrap());
    let key_bits = issuer
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .raw_bytes();
    let key_hash = Sha1::digest(key_bits);
    let time = |day| OcspGeneralizedTime::from(DateTime::new(2027, 1, day, 0, 0, 0).unwrap());
    let status = if revoked {
        CertStatus::Revoked(RevokedInfo {
            revocation_time: time(10),
            revocation_reason: Some(CrlReason::KeyCompromise),
        })
    } else {
        CertStatus::Good(Null)
    };
    let data = ResponseData {
        version: Version::V1,
        responder_id: ResponderId::ByKey(OctetString::new(key_hash.to_vec()).unwrap()),
        produced_at: time(14),
        responses: vec![SingleResponse {
            cert_id: CertId {
                hash_algorithm: AlgorithmIdentifierOwned {
                    oid: "1.3.14.3.2.26".parse().unwrap(),
                    parameters: Some(Null.into()),
                },
                issuer_name_hash: OctetString::new(name_hash.to_vec()).unwrap(),
                issuer_key_hash: OctetString::new(key_hash.to_vec()).unwrap(),
                serial_number: Serial::new(&[42]).unwrap(),
            },
            cert_status: status,
            this_update: time(14),
            next_update: Some(OcspGeneralizedTime::from(
                DateTime::new(2027, 2, 14, 0, 0, 0).unwrap(),
            )),
            single_extensions: None,
        }],
        response_extensions: None,
    };
    let key = SigningKey::from_pkcs8_der(&signer.key.serialize_der()).unwrap();
    let signature: DerSignature = key.sign(&data.to_der().unwrap());
    let basic = BasicOcspResponse {
        tbs_response_data: data,
        signature_algorithm: AlgorithmIdentifierOwned {
            // ecdsa-with-SHA256
            oid: "1.2.840.10045.4.3.2".parse().unwrap(),
            parameters: None,
        },
        signature: BitString::from_bytes(signature.as_bytes()).unwrap(),
        certs: None,
    };
    OcspResponse {
        response_status: OcspResponseStatus::Successful,
        response_bytes: Some(ResponseBytes {
            // id-pkix-ocsp-basic
            response_type: "1.3.6.1.5.5.7.48.1.1".parse().unwrap(),
            response: OctetString::new(basic.to_der().unwrap()).unwrap(),
        }),
    }
    .to_der()
    .unwrap()
}

#[test]
fn a_certificate_the_ocsp_responder_calls_revoked_is_revoked() {
    let ca = ca();
    let message = sign(&with_ocsp(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(OCSP_URL, &ocsp_answer(&ca, &ca, true));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Revoked);
    assert!(note(&found).contains("revoked"), "{}", note(&found));
    assert_eq!(ring.requested(), [OCSP_URL]);
}

#[test]
fn a_certificate_the_ocsp_responder_calls_good_is_valid() {
    let ca = ca();
    let message = sign(&with_ocsp(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(OCSP_URL, &ocsp_answer(&ca, &ca, false));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));
    assert!(note(&found).is_empty(), "{}", note(&found));
}

#[test]
fn an_ocsp_answer_signed_by_a_stranger_is_not_believed() {
    let ca = ca();
    let stranger = self::ca();
    let message = sign(&with_ocsp(&ca));
    let ring = Ring::new()
        .authority(&ca.der)
        .serving(OCSP_URL, &ocsp_answer(&ca, &stranger, true));
    let found = open(&message, ALICE, &ring);
    // Neither revoked on a stranger's word nor silently good.
    assert_eq!(status(&found), SignatureStatus::Valid);
    assert!(note(&found).contains("signature"), "{}", note(&found));
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// The certificate of an intermediate that issued `leaf` points to it.
fn pointing_to(url: &str) -> CertificateParams {
    // AuthorityInfoAccessSyntax with one `id-ad-caIssuers` description.
    let method = tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x02]);
    let description = tlv(0x30, &[method, tlv(0x86, url.as_bytes())].concat());
    let mut params = leaf_params(ALICE);
    params
        .custom_extensions
        .push(rcgen::CustomExtension::from_oid_content(
            &[1, 3, 6, 1, 5, 5, 7, 1, 1],
            tlv(0x30, &description),
        ));
    params
}

#[test]
fn a_chain_through_an_intermediate_ends_at_the_added_root() {
    let root = ca();
    let intermediate = authority(
        "Test Mail Intermediate",
        Some(&root),
        BasicConstraints::Constrained(0),
    );
    let message = sign(&person(&leaf_params(ALICE), Some(&intermediate)));
    let found = open(&message, ALICE, &Ring::new().authority(&root.der));
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));
    // The intermediate alone is not an authority anyone added.
    let found = open(&message, ALICE, &Ring::new());
    assert_eq!(status(&found), SignatureStatus::Untrusted);
}

#[test]
fn an_intermediate_the_message_leaves_out_is_fetched_from_the_certificate() {
    let url = "http://ca.example/intermediate.cer";
    let root = ca();
    let intermediate = authority(
        "Test Mail Intermediate",
        Some(&root),
        BasicConstraints::Constrained(0),
    );
    let message = sign(&issued(&pointing_to(url), Some(&intermediate), false));

    let ring = Ring::new()
        .authority(&root.der)
        .serving(url, &intermediate.der);
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Valid, "{}", note(&found));
    assert_eq!(ring.requested(), [url]);

    // When the issuer cannot be fetched the path cannot be built.
    let found = open(&message, ALICE, &Ring::new().authority(&root.der));
    assert_eq!(status(&found), SignatureStatus::Untrusted);
}

#[test]
fn certificates_that_all_issued_one_another_end_the_search() {
    // Seven certificates of one name and key: every order of six of them
    // is a path, and a message can carry as many as it likes.
    let loop_key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, "Loop");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    params.not_before = date_time_ymd(2025, 1, 1);
    params.not_after = date_time_ymd(2035, 1, 1);
    let people: Vec<KeyMaterial> = (1..=7_u64)
        .map(|serial| {
            params.serial_number = Some(SerialNumber::from(serial));
            let issuer = params.self_signed(&loop_key).unwrap();
            let key = KeyPair::generate().unwrap();
            let cert = leaf_params(ALICE)
                .signed_by(&key, &Issuer::from_params(&params, &loop_key))
                .unwrap();
            let data = [cert.pem(), key.serialize_pem(), issuer.pem()].concat();
            import_one(data.as_bytes(), None)
        })
        .collect();
    let ring = people
        .iter()
        .fold(Ring::new(), |ring, person| ring.held(&public_only(person)));

    let found = open(&sign(people.first().unwrap()), ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Untrusted);
    assert!(
        note(&found).contains("too many certificates"),
        "{}",
        note(&found)
    );
}

/// Ten people certified by ten certificates of one authority's name and key,
/// each naming its own place to fetch the authority above, which nobody has.
fn certified_by_ten_places() -> Vec<KeyMaterial> {
    let above = authority("Above", None, BasicConstraints::Unconstrained);
    let loop_key = KeyPair::generate().unwrap();
    (1..=10_u64)
        .map(|serial| {
            let mut params = pointing_to(&format!("http://ca.example/{serial}.cer"));
            params.subject_alt_names.clear();
            params.extended_key_usages.clear();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params.distinguished_name.push(DnType::CommonName, "Loop");
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
            params.serial_number = Some(SerialNumber::from(serial));
            let issuer = params
                .signed_by(&loop_key, &Issuer::from_params(&above.params, &above.key))
                .unwrap();
            let key = KeyPair::generate().unwrap();
            let cert = leaf_params(ALICE)
                .signed_by(&key, &Issuer::from_params(&params, &loop_key))
                .unwrap();
            let data = [cert.pem(), key.serialize_pem(), issuer.pem()].concat();
            import_one(data.as_bytes(), None)
        })
        .collect()
}

#[test]
fn one_search_for_a_chain_asks_the_network_a_handful_of_times() {
    let people = certified_by_ten_places();
    let message = sign(people.first().unwrap());
    let ring = people
        .iter()
        .fold(Ring::new(), |ring, person| ring.held(&public_only(person)));
    let found = open(&message, ALICE, &ring);
    assert_eq!(status(&found), SignatureStatus::Untrusted);
    assert_eq!(ring.requested().len(), 8, "{:?}", ring.requested());
}

/// Twenty seconds pass between one look and the next.
struct SlowClock(AtomicI64);

impl Clock for SlowClock {
    fn now(&self) -> i64 {
        self.0.fetch_add(20, Ordering::Relaxed)
    }
}

#[test]
fn a_search_for_a_chain_stops_asking_when_its_time_is_up() {
    let people = certified_by_ten_places();
    let message = sign(people.first().unwrap());
    let ring = people
        .iter()
        .fold(Ring::new(), |ring, person| ring.held(&public_only(person)));
    Cryptography::new(Arc::new(SlowClock(AtomicI64::new(NOW))))
        .unprotect(&message, Some(ALICE), &ring)
        .unwrap()
        .unwrap();
    assert_eq!(ring.requested().len(), 1, "{:?}", ring.requested());
}

#[test]
fn nothing_is_fetched_once_no_more_certificates_would_be_tried() {
    let real = ca();
    let signer = issued(
        &pointing_to("http://ca.example/real.cer"),
        Some(&real),
        false,
    );
    let message = sign(&signer);
    // More certificates of the issuer's name than are ever tried, none of
    // which issued the signer's.
    let mut crowded = public_only(&signer);
    for _ in 0..129 {
        crowded.public.extend(ca().der);
    }
    let ring = Ring::new().held(&crowded);
    let found = open(&message, ALICE, &ring);
    assert!(
        note(&found).contains("too many certificates"),
        "{}",
        note(&found)
    );
    assert_eq!(ring.requested(), Vec::<String>::new());
}

#[test]
fn a_path_longer_than_an_authority_allows_is_not_valid() {
    let root = ca();
    // `first` may have `allowed` authorities below it; the path has one.
    for (allowed, expected) in [(0, SignatureStatus::Untrusted), (1, SignatureStatus::Valid)] {
        let first = authority("First", Some(&root), BasicConstraints::Constrained(allowed));
        let second = authority("Second", Some(&first), BasicConstraints::Constrained(0));
        let key = KeyPair::generate().unwrap();
        let cert = leaf_params(ALICE)
            .signed_by(&key, &Issuer::from_params(&second.params, &second.key))
            .unwrap();
        let data = [
            cert.pem(),
            key.serialize_pem(),
            second.pem.clone(),
            first.pem.clone(),
        ]
        .concat();
        let message = sign(&import_one(data.as_bytes(), None));
        let found = open(&message, ALICE, &Ring::new().authority(&root.der));
        assert_eq!(status(&found), expected, "{allowed}: {}", note(&found));
    }
}
