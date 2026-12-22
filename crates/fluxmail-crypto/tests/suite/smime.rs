//! S/MIME: certificate and key import in every container, signing and
//! encrypting round trips for RSA and ECDSA, and messages made by OpenSSL
//! (`tests/fixtures/smime`).

use base64::Engine as _;
use cms::content_info::{CmsVersion, ContentInfo};
use cms::enveloped_data::{
    EnvelopedData, KeyAgreeRecipientInfo, OriginatorIdentifierOrKey, RecipientInfo,
};
use der::Decode;
use fluxmail_engine::{Crypto, CryptoError, KeyMaterial, Protect, Unprotected};
use fluxmail_proto::{CryptoScheme, SignatureStatus};
use spki::AlgorithmIdentifierOwned;

use crate::ring::{
    NOW, Ring, crypto, fixture, fixture_text, import_one, inner, public_only, split, stored,
};

const PASSPHRASE: &str = "correct horse";

/// A certificate with its private key and chain, as the engine stores it.
fn person(name: &str) -> KeyMaterial {
    let data = [
        fixture(&format!("smime/{name}.pem")),
        fixture(&format!("smime/{name}.key")),
        fixture("smime/ca.pem"),
    ]
    .concat();
    let key = import_one(&data, None);
    assert!(key.secret.is_some(), "{name}");
    key
}

fn cert_only(name: &str) -> KeyMaterial {
    import_one(&fixture(&format!("smime/{name}.pem")), None)
}

fn protect(
    sign: Option<&KeyMaterial>,
    encrypt_to: &[&KeyMaterial],
    entity: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let sign = sign.map(stored);
    let publics: Vec<&[u8]> = encrypt_to.iter().map(|key| key.public.as_slice()).collect();
    crypto().protect(&Protect {
        scheme: CryptoScheme::Smime,
        entity,
        sign: sign.as_ref(),
        encrypt_to: &publics,
        hidden_to: &[],
        inline: false,
    })
}

fn open(
    message: &[u8],
    sender: Option<&str>,
    ring: &Ring,
) -> Result<Option<Unprotected>, CryptoError> {
    crypto().unprotect(message, sender, ring)
}

fn opened(message: &[u8], sender: Option<&str>, ring: &Ring) -> Unprotected {
    open(message, sender, ring)
        .unwrap()
        .expect("a protected message")
}

fn status_of(found: &Unprotected) -> SignatureStatus {
    found
        .security
        .signature
        .as_ref()
        .expect("a signature")
        .status
}

fn der_of(body: &str) -> Vec<u8> {
    let compact: String = body.split_whitespace().collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .unwrap()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// OID 2.16.840.1.101.3.4.1.42, aes256-CBC.
const AES256_CBC: [u8; 9] = [0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2A];
/// OID 1.2.840.113549.1.1.1, rsaEncryption (PKCS #1 v1.5 key transport).
const RSA_ENCRYPTION: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];

// ---------------------------------------------------------------------------
// Import and export
// ---------------------------------------------------------------------------

#[test]
fn a_certificate_is_described() {
    let key = cert_only("alice");
    assert_eq!(key.scheme, CryptoScheme::Smime);
    assert_eq!(key.addresses, ["alice@example.com"]);
    assert_eq!(key.names.len(), 1);
    assert!(key.names[0].contains("Alice Example"), "{:?}", key.names);
    assert_eq!(key.fingerprint.len(), 64);
    assert!(
        key.fingerprint
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
    );
    assert!(key.created > 1_700_000_000 && key.created <= NOW);
    // Valid for a hundred years.
    assert!(key.expires.unwrap() > key.created + 90 * 365 * 86_400);
    assert_eq!(key.secret, None);
}

#[test]
fn the_fingerprint_is_the_sha256_of_the_der() {
    use sha2::{Digest, Sha256};
    let der = fixture("smime/alice.der");
    let key = import_one(&der, None);
    let expected: String = Sha256::digest(&der)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    assert_eq!(key.fingerprint, expected);
    assert_eq!(key.public, der);
}

#[test]
fn pem_and_der_are_the_same_certificate() {
    let pem = cert_only("alice");
    let der = import_one(&fixture("smime/alice.der"), None);
    assert_eq!(pem.fingerprint, der.fingerprint);
    assert_eq!(pem.public, der.public);
}

#[test]
fn a_bundle_with_a_key_and_a_ca_is_one_entry_with_its_chain() {
    let key = import_one(&fixture("smime/alice.bundle.pem"), None);
    assert_eq!(key.fingerprint, cert_only("alice").fingerprint);
    let secret = key.secret.as_deref().expect("a secret part");
    assert!(
        secret.starts_with("-----BEGIN PRIVATE KEY-----"),
        "{secret}"
    );
    // The leaf first, then the CA that issued it.
    let pem = crypto().export(CryptoScheme::Smime, &key.public).unwrap();
    assert_eq!(pem.matches("-----BEGIN CERTIFICATE-----").count(), 2);
    assert!(key.public.starts_with(&cert_only("alice").public));
    assert!(key.public.len() > cert_only("alice").public.len());
}

#[test]
fn the_certificates_of_a_bundle_are_entries_and_the_ca_rides_along() {
    let data = [
        fixture("smime/alice.pem"),
        fixture("smime/bob.pem"),
        fixture("smime/ca.pem"),
    ]
    .concat();
    let keys = crypto().import(&data, None).unwrap();
    let mut addresses: Vec<&str> = keys
        .iter()
        .flat_map(|key| key.addresses.iter().map(String::as_str))
        .collect();
    addresses.sort_unstable();
    assert_eq!(addresses, ["alice@example.com", "bob@example.com"]);
    assert!(
        keys.iter()
            .all(|key| key.public.len() > cert_only("alice").public.len())
    );
}

#[test]
fn every_private_key_encoding_is_read() {
    let alice = cert_only("alice");
    let carol = cert_only("carol");
    let cases = [
        ("alice.pem", "alice.key", &alice),
        ("alice.pem", "alice.key.pkcs1.pem", &alice),
        ("carol.pem", "carol.key", &carol),
        ("carol.pem", "carol.key.sec1.pem", &carol),
    ];
    for (certificate, private, expected) in cases {
        let data = [
            fixture(&format!("smime/{certificate}")),
            fixture(&format!("smime/{private}")),
        ]
        .concat();
        let key = import_one(&data, None);
        assert_eq!(key.fingerprint, expected.fingerprint, "{private}");
        // Whatever came in, the stored secret is PKCS #8.
        let secret = key
            .secret
            .as_deref()
            .unwrap_or_else(|| panic!("{private}: no secret"));
        assert!(
            secret.starts_with("-----BEGIN PRIVATE KEY-----"),
            "{private}: {secret}"
        );
    }
}

#[test]
fn an_encrypted_private_key_needs_its_passphrase() {
    let data = [
        fixture("smime/alice.pem"),
        fixture("smime/alice.key.enc.pem"),
    ]
    .concat();
    assert!(matches!(
        crypto().import(&data, None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().import(&data, Some("wrong")),
        Err(CryptoError::WrongPassphrase)
    ));
    let key = import_one(&data, Some(PASSPHRASE));
    let secret = key.secret.expect("a secret part");
    // Unprotected in the store: it imports again without a passphrase.
    let again = import_one(
        &[fixture("smime/alice.pem"), secret.into_bytes()].concat(),
        None,
    );
    assert!(again.secret.is_some());
}

#[test]
fn a_pkcs12_file_is_opened_with_its_passphrase() {
    let data = fixture("smime/alice.p12");
    assert!(matches!(
        crypto().import(&data, None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().import(&data, Some("wrong")),
        Err(CryptoError::WrongPassphrase)
    ));
    let key = import_one(&data, Some(PASSPHRASE));
    assert_eq!(key.fingerprint, cert_only("alice").fingerprint);
    assert!(key.secret.is_some());
    // Its CA rode along.
    assert!(key.public.len() > cert_only("alice").public.len());
    let carol = import_one(&fixture("smime/carol.p12"), Some(PASSPHRASE));
    assert_eq!(carol.fingerprint, cert_only("carol").fingerprint);
    assert!(carol.secret.is_some());
}

#[test]
fn a_key_taken_from_pkcs12_signs() {
    let key = import_one(&fixture("smime/alice.p12"), Some(PASSPHRASE));
    let signed = protect(Some(&key), &[], &inner()).unwrap();
    let ring = Ring::new().trusted(&public_only(&key));
    assert_eq!(
        status_of(&opened(&signed, Some("alice@example.com"), &ring)),
        SignatureStatus::Valid
    );
}

#[test]
fn a_private_key_without_its_certificate_is_refused() {
    let error = crypto()
        .import(&fixture("smime/alice.key"), None)
        .unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn garbage_is_not_a_certificate() {
    assert!(
        crypto()
            .import(
                b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
                None
            )
            .is_err()
    );
    assert!(
        crypto()
            .import(&[0x30, 0x03, 0x02, 0x01, 0x00], None)
            .is_err()
    );
    assert!(crypto().import(b"", None).is_err());
}

#[test]
fn an_exported_certificate_is_pem_and_imports_back() {
    let key = person("alice");
    let pem = crypto().export(CryptoScheme::Smime, &key.public).unwrap();
    assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"));
    assert!(!pem.contains("PRIVATE KEY"));
    let again = import_one(pem.as_bytes(), None);
    // The first certificate is the leaf.
    assert_eq!(again.fingerprint, key.fingerprint);
}

// ---------------------------------------------------------------------------
// Signing
// ---------------------------------------------------------------------------

#[test]
fn a_signed_entity_is_multipart_signed_with_a_detached_signature() {
    let alice = person("alice");
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let (head, body) = split(&signed);
    assert!(
        head.starts_with("Content-Type: multipart/signed;"),
        "{head}"
    );
    assert!(head.contains("protocol=\"application/pkcs7-signature\""));
    assert!(head.contains("micalg=sha-256"), "{head}");
    assert!(body.contains("Content-Type: application/pkcs7-signature"));
    assert!(body.contains("Content-Transfer-Encoding: base64"));
    assert!(body.contains("Hello Bob,\r\nthis is the plain text.\r\n"));
    assert!(!signed.windows(2).any(|pair| pair == b"\n\n"));
}

#[test]
fn every_signing_algorithm_round_trips() {
    for (name, shown) in [("alice", "RSA"), ("carol", "P-256"), ("dave", "P-384")] {
        let signer = person(name);
        let address = format!("{name}@example.com");
        let signed = protect(Some(&signer), &[], &inner()).unwrap();
        let ring = Ring::new().trusted(&public_only(&signer));
        let found = opened(&signed, Some(&address), &ring);
        assert_eq!(status_of(&found), SignatureStatus::Valid, "{shown}");
        let signature = found.security.signature.unwrap();
        assert_eq!(
            signature.fingerprint.as_deref(),
            Some(signer.fingerprint.as_str())
        );
        assert!(signature.signer.unwrap().contains("Example"));
        assert_eq!(found.entity.as_deref(), Some(inner().as_slice()), "{shown}");
        assert_eq!(found.security.scheme, CryptoScheme::Smime);
        assert!(!found.security.encrypted);
        assert!(found.learned.is_none());
    }
}

#[test]
fn a_changed_entity_is_an_invalid_signature() {
    let alice = person("alice");
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let text = String::from_utf8(signed)
        .unwrap()
        .replace("plain text", "plain TEXT");
    let ring = Ring::new().trusted(&public_only(&alice));
    let found = opened(text.as_bytes(), Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Invalid);
}

#[test]
fn a_changed_signature_value_is_an_invalid_signature() {
    for name in ["alice", "carol"] {
        let signer = person(name);
        let signed = String::from_utf8(protect(Some(&signer), &[], &inner()).unwrap()).unwrap();
        // The signature value is the last thing in the CMS structure: change
        // the first character of the last base64 line.
        let end = signed.rfind("\r\n--").unwrap();
        let line_start = signed.get(..end).unwrap().trim_end().rfind("\r\n").unwrap() + 2;
        let mut broken = signed.clone().into_bytes();
        broken[line_start] = if broken[line_start] == b'A' {
            b'B'
        } else {
            b'A'
        };
        let ring = Ring::new().trusted(&public_only(&signer));
        let found = opened(&broken, Some(&format!("{name}@example.com")), &ring);
        assert_eq!(status_of(&found), SignatureStatus::Invalid, "{name}");
    }
}

#[test]
fn a_signature_from_a_certificate_the_engine_does_not_hold_is_untrusted_and_learned() {
    let alice = person("alice");
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    // The certificate rides along inside the signature.
    let found = opened(&signed, Some("alice@example.com"), &Ring::new());
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    let learned = found.learned.expect("the signer's certificate");
    assert_eq!(learned.fingerprint, alice.fingerprint);
    assert_eq!(learned.addresses, ["alice@example.com"]);
    assert_eq!(learned.secret, None);
    assert!(learned.public.starts_with(&cert_only("alice").public));
    // Holding the certificate is not trusting it: the next message from the
    // same self-issued certificate is as untrusted as the first, and teaches
    // nothing.
    let ring = Ring::new().held(&learned);
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    assert!(found.learned.is_none());
    // Only the person's own decision makes it valid.
    let ring = Ring::new().trusted(&learned);
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
}

#[test]
fn a_certificate_for_another_address_than_the_senders_is_not_learned() {
    let signed = protect(Some(&person("alice")), &[], &inner()).unwrap();
    for sender in [Some("mallory@example.com"), None] {
        let found = opened(&signed, sender, &Ring::new());
        assert_eq!(status_of(&found), SignatureStatus::Untrusted);
        assert!(found.learned.is_none());
    }
}

#[test]
fn a_certificate_found_by_fingerprint_only_is_not_learned_again() {
    let alice = person("alice");
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let ring = Ring::new().known(&public_only(&alice));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    assert!(found.learned.is_none());
}

#[test]
fn a_certificate_held_for_another_address_does_not_make_a_signature_valid() {
    let alice = person("alice");
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let ring = Ring::new().trusted(&public_only(&alice));
    let found = opened(&signed, Some("mallory@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    let found = opened(&signed, None, &ring);
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
}

#[test]
fn a_signed_entity_must_be_seven_bit() {
    let alice = person("alice");
    let entity = "Content-Type: text/plain; charset=utf-8\r\n\r\nGr\u{fc}\u{df}e\r\n";
    let error = protect(Some(&alice), &[], entity.as_bytes()).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn signing_needs_the_private_key_and_a_signing_certificate() {
    // No private key.
    let error = protect(Some(&cert_only("alice")), &[], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
    // A certificate whose key usage is for encryption only is not exercised
    // here; one that expired is.
    let eve = person("eve");
    let error = protect(Some(&eve), &[], &inner()).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unusable(text) if text.contains("expired")),
        "{error:?}"
    );
    // A key that does not belong to the certificate.
    let mismatched = KeyMaterial {
        secret: person("bob").secret,
        ..cert_only("alice")
    };
    let error = protect(Some(&mismatched), &[], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

// ---------------------------------------------------------------------------
// Encryption
// ---------------------------------------------------------------------------

#[test]
fn an_encrypted_entity_is_enveloped_data_with_aes_256_cbc_and_rsa() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(None, &[&bob, &alice], &inner()).unwrap();
    let (head, body) = split(&message);
    assert!(
        head.starts_with("Content-Type: application/pkcs7-mime;"),
        "{head}"
    );
    assert!(head.contains("smime-type=enveloped-data"));
    assert!(head.contains("Content-Transfer-Encoding: base64"));
    assert!(head.contains("Content-Disposition: attachment; filename=\"smime.p7m\""));
    let der = der_of(&body);
    assert!(
        contains(&der, &AES256_CBC),
        "content encryption is AES-256-CBC"
    );
    assert!(
        contains(&der, &RSA_ENCRYPTION),
        "key transport is RSA PKCS #1 v1.5"
    );
    assert!(!contains(&der, b"plain text"));
    assert!(body.lines().all(|line| line.len() <= 76));
}

#[test]
fn every_recipient_opens_an_encrypted_entity() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(None, &[&bob, &alice], &inner()).unwrap();
    for reader in [&alice, &bob] {
        let found = opened(
            &message,
            Some("alice@example.com"),
            &Ring::new().own(reader),
        );
        assert!(found.security.encrypted);
        assert!(found.security.decrypted);
        assert_eq!(found.security.scheme, CryptoScheme::Smime);
        assert!(found.security.signature.is_none());
        assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    }
}

#[test]
fn a_stranger_cannot_open_an_encrypted_entity() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(None, &[&bob], &inner()).unwrap();
    // Alice's certificate is not among the recipients.
    let found = opened(&message, None, &Ring::new().own(&alice));
    assert!(found.security.encrypted);
    assert!(!found.security.decrypted);
    assert_eq!(found.entity, None);
    // Nor does an EC key that no entry names, or none at all.
    let found = opened(&message, None, &Ring::new().own(&person("carol")));
    assert!(found.security.encrypted && !found.security.decrypted);
    let found = opened(&message, None, &Ring::new());
    assert!(found.security.encrypted && !found.security.decrypted);
    // A certificate without its private key does not open anything.
    let found = opened(&message, None, &Ring::new().own(&public_only(&bob)));
    assert!(!found.security.decrypted);
}

#[test]
fn an_eight_bit_entity_can_be_encrypted() {
    let bob = person("bob");
    let entity = "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nGr\u{fc}\u{df}e\r\n";
    let message = protect(None, &[&bob], entity.as_bytes()).unwrap();
    assert!(message.is_ascii());
    let found = opened(&message, None, &Ring::new().own(&bob));
    assert_eq!(found.entity.as_deref(), Some(entity.as_bytes()));
}

#[test]
fn a_large_entity_round_trips() {
    let bob = person("bob");
    let mut entity =
        b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n"
            .to_vec();
    for line in 0..20_000 {
        entity.extend_from_slice(format!("{line:0>70}\r\n").as_bytes());
    }
    let message = protect(None, &[&bob], &entity).unwrap();
    let found = opened(&message, None, &Ring::new().own(&bob));
    assert_eq!(found.entity.as_deref(), Some(entity.as_slice()));
}

#[test]
fn encrypting_to_a_certificate_that_cannot_receive_is_refused() {
    let bob = person("bob");
    // An ECDSA certificate for signing only: encrypting to an EC key needs
    // keyAgreement.
    let error = protect(None, &[&cert_only("grace")], &inner()).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unusable(text) if text.contains("encryption")),
        "{error:?}"
    );
    // An RSA certificate whose key usage lacks keyEncipherment.
    let error = protect(None, &[&cert_only("frank")], &inner()).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unusable(text) if text.contains("encryption")),
        "{error:?}"
    );
    // An expired certificate.
    let error = protect(None, &[&cert_only("eve")], &inner()).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unusable(text) if text.contains("expired")),
        "{error:?}"
    );
    // One bad recipient spoils the lot.
    let error = protect(None, &[&bob, &cert_only("eve")], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

#[test]
fn nothing_to_do_is_refused() {
    let error = protect(None, &[], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn a_recipient_that_is_not_a_certificate_is_refused() {
    let alice = person("alice");
    let publics: [&[u8]; 1] = [b"not a certificate"];
    let error = crypto()
        .protect(&Protect {
            scheme: CryptoScheme::Smime,
            entity: &inner(),
            sign: Some(&stored(&alice)),
            encrypt_to: &publics,
            hidden_to: &[],
            inline: false,
        })
        .unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

// ---------------------------------------------------------------------------
// Sign and encrypt
// ---------------------------------------------------------------------------

#[test]
fn a_signed_and_encrypted_entity_is_one_envelope() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let (head, body) = split(&message);
    assert!(
        head.starts_with("Content-Type: application/pkcs7-mime;"),
        "{head}"
    );
    assert!(head.contains("smime-type=enveloped-data"));
    assert!(!body.contains("multipart/signed"));
}

#[test]
fn the_recipient_sees_the_signature_inside() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&bob).trusted(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.encrypted && found.security.decrypted);
    let signature = found.security.signature.clone().expect("a signature");
    assert_eq!(signature.status, SignatureStatus::Valid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn the_sender_reads_her_own_signed_and_encrypted_message() {
    let (alice, bob) = (person("alice"), person("bob"));
    let message = protect(Some(&alice), &[&bob, &alice], &inner()).unwrap();
    let found = opened(
        &message,
        Some("alice@example.com"),
        &Ring::new().own(&alice),
    );
    assert!(found.security.decrypted);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    // The signature was checked against the certificate inside it.
    assert_ne!(status_of(&found), SignatureStatus::Invalid);
}

#[test]
fn signing_with_ecdsa_and_encrypting_to_rsa_works() {
    let (carol, bob) = (person("carol"), person("bob"));
    let message = protect(Some(&carol), &[&bob, &carol], &inner()).unwrap();
    let ring = Ring::new().own(&bob).trusted(&public_only(&carol));
    let found = opened(&message, Some("carol@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    // Carol's own certificate is a recipient too: she reads her sent copy.
    let found = opened(
        &message,
        Some("carol@example.com"),
        &Ring::new().own(&carol).trusted(&public_only(&carol)),
    );
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn signing_with_ecdsa_and_encrypting_to_ec_works() {
    let (carol, dave) = (person("carol"), person("dave"));
    let message = protect(Some(&carol), &[&dave, &carol], &inner()).unwrap();
    let ring = Ring::new().own(&dave).trusted(&public_only(&carol));
    let found = opened(&message, Some("carol@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    let ring = Ring::new().own(&carol).trusted(&public_only(&carol));
    let found = opened(&message, Some("carol@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
}

#[test]
fn a_certificate_for_signing_signs_what_others_encrypt() {
    // Grace's certificate is for signing only: it signs a message encrypted
    // to other certificates, and is refused as one of those.
    let (grace, bob) = (person("grace"), person("bob"));
    let message = protect(Some(&grace), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&bob).trusted(&public_only(&grace));
    let found = opened(&message, Some("grace@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    let error = protect(Some(&grace), &[&bob, &grace], &inner()).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unusable(text) if text.contains("encryption")),
        "{error:?}"
    );
    // Signing alone is fine.
    assert!(protect(Some(&grace), &[], &inner()).is_ok());
}

// ---------------------------------------------------------------------------
// Key agreement (ECDH) recipients
// ---------------------------------------------------------------------------

fn envelope(message: &[u8]) -> EnvelopedData {
    let (_, body) = split(message);
    let info = ContentInfo::from_der(&der_of(&body)).unwrap();
    info.content.decode_as::<EnvelopedData>().unwrap()
}

fn agreements(message: &[u8]) -> Vec<KeyAgreeRecipientInfo> {
    envelope(message)
        .recip_infos
        .0
        .iter()
        .filter_map(|info| match info {
            RecipientInfo::Kari(info) => Some(info.clone()),
            _ => None,
        })
        .collect()
}

fn ephemeral_point(info: &KeyAgreeRecipientInfo) -> Vec<u8> {
    let OriginatorIdentifierOrKey::OriginatorKey(key) = &info.originator else {
        panic!("the sender is named by an ephemeral key");
    };
    key.public_key.raw_bytes().to_vec()
}

#[test]
fn an_ec_recipient_gets_an_ephemeral_static_ecdh_entry() {
    let (alice, carol, dave) = (person("alice"), person("carol"), person("dave"));
    let message = protect(None, &[&alice, &carol, &dave], &inner()).unwrap();
    assert_eq!(envelope(&message).version, CmsVersion::V2);
    // One entry per EC recipient; RSA stays a key transport entry.
    let entries = agreements(&message);
    assert_eq!(entries.len(), 2);
    // (uncompressed point length, KDF scheme) per curve: P-256 with
    // dhSinglePass-stdDH-sha256kdf, P-384 with -sha384kdf.
    for (length, scheme) in [(65, "1.3.132.1.11.1"), (97, "1.3.132.1.11.2")] {
        let entry = entries
            .iter()
            .find(|entry| ephemeral_point(entry).len() == length)
            .unwrap_or_else(|| panic!("an entry with a {length} byte ephemeral key"));
        assert_eq!(ephemeral_point(entry).first(), Some(&0x04));
        assert_eq!(entry.version, CmsVersion::V3);
        assert_eq!(entry.key_enc_alg.oid.to_string(), scheme);
        // The content key is wrapped with AES-256 (RFC 3394): 32 + 8 bytes.
        let wrap = entry
            .key_enc_alg
            .parameters
            .as_ref()
            .unwrap()
            .decode_as::<AlgorithmIdentifierOwned>()
            .unwrap();
        assert_eq!(wrap.oid.to_string(), "2.16.840.1.101.3.4.1.45");
        assert!(wrap.parameters.is_none());
        assert_eq!(entry.ukm.as_ref().map(|ukm| ukm.as_bytes().len()), Some(64));
        assert_eq!(entry.recipient_enc_keys.len(), 1);
        assert_eq!(
            entry
                .recipient_enc_keys
                .first()
                .unwrap()
                .enc_key
                .as_bytes()
                .len(),
            40
        );
    }
}

#[test]
fn every_kind_of_recipient_opens_a_mixed_envelope() {
    let (alice, carol, dave) = (person("alice"), person("carol"), person("dave"));
    let message = protect(None, &[&alice, &carol, &dave], &inner()).unwrap();
    for reader in [&alice, &carol, &dave] {
        let found = opened(&message, None, &Ring::new().own(reader));
        assert!(found.security.encrypted && found.security.decrypted);
        assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    }
}

#[test]
fn each_key_agreement_entry_has_its_own_ephemeral_key() {
    let carol = person("carol");
    let first = protect(None, &[&carol], &inner()).unwrap();
    let second = protect(None, &[&carol], &inner()).unwrap();
    let (first, second) = (agreements(&first), agreements(&second));
    assert_ne!(ephemeral_point(&first[0]), ephemeral_point(&second[0]));
    assert_ne!(first[0].ukm, second[0].ukm);
}

#[test]
fn a_key_agreement_envelope_is_for_its_recipient_only() {
    let (carol, dave, grace) = (person("carol"), person("dave"), person("grace"));
    let message = protect(None, &[&carol], &inner()).unwrap();
    // A key on the other curve, and an RSA key.
    for stranger in [&dave, &person("alice")] {
        let found = opened(&message, None, &Ring::new().own(stranger));
        assert!(found.security.encrypted && !found.security.decrypted);
    }
    // Carol's certificate with another P-256 key: the entry names it, but
    // the agreed secret cannot unwrap the content key.
    let impostor = KeyMaterial {
        secret: grace.secret.clone(),
        ..carol.clone()
    };
    let found = opened(&message, None, &Ring::new().own(&impostor));
    assert!(found.security.encrypted && !found.security.decrypted);
    assert_eq!(found.entity, None);
    // The right key still opens it.
    assert!(
        opened(&message, None, &Ring::new().own(&carol))
            .security
            .decrypted
    );
}

#[test]
fn a_large_entity_round_trips_to_an_ec_recipient() {
    let dave = person("dave");
    let mut entity =
        b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n"
            .to_vec();
    for line in 0..5_000 {
        entity.extend_from_slice(format!("{line:0>70}\r\n").as_bytes());
    }
    let message = protect(None, &[&dave], &entity).unwrap();
    let found = opened(&message, None, &Ring::new().own(&dave));
    assert_eq!(found.entity.as_deref(), Some(entity.as_slice()));
}

// ---------------------------------------------------------------------------
// What is not protected
// ---------------------------------------------------------------------------

#[test]
fn a_plain_message_is_not_protected() {
    let ring = Ring::new();
    for entity in [
        &b"Content-Type: text/plain\r\n\r\nJust text.\r\n"[..],
        b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nhi\r\n--x--\r\n",
        b"Content-Type: application/octet-stream\r\n\r\nbinary\r\n",
    ] {
        assert!(open(entity, Some("a@b.c"), &ring).unwrap().is_none(), "{entity:?}");
    }
}

#[test]
fn a_multipart_signed_with_a_foreign_protocol_is_left_alone() {
    let message = b"Content-Type: multipart/signed; protocol=\"application/x-other\"; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b\r\n\r\ny\r\n--b--\r\n";
    assert!(open(message, None, &Ring::new()).unwrap().is_none());
}

#[test]
fn damaged_enveloped_data_is_reported() {
    let message = b"Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n";
    assert!(open(message, None, &Ring::new()).is_err());
}

// ---------------------------------------------------------------------------
// Made by OpenSSL
// ---------------------------------------------------------------------------

fn openssl_ring() -> Ring {
    let alice = person("alice");
    let bob = person("bob");
    let carol = person("carol");
    let dave = person("dave");
    Ring::new()
        .own(&alice)
        .own(&bob)
        .trusted(&public_only(&alice))
        .trusted(&public_only(&carol))
        .trusted(&public_only(&dave))
}

fn alice_only() -> Ring {
    let alice = person("alice");
    Ring::new().own(&alice).trusted(&public_only(&alice))
}

fn inner_txt() -> Vec<u8> {
    fixture("smime/inner.txt")
}

#[test]
fn an_openssl_detached_signature_is_valid() {
    let found = opened(
        &fixture("smime/signed-detached.eml"),
        Some("alice@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    let signature = found.security.signature.clone().unwrap();
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(cert_only("alice").fingerprint.as_str())
    );
    assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
    assert!(!found.security.encrypted);
}

#[test]
fn an_openssl_detached_signature_over_changed_content_is_invalid() {
    let text = fixture_text("smime/signed-detached.eml").replace("Hello Bob", "Hello Eve");
    let found = opened(text.as_bytes(), Some("alice@example.com"), &openssl_ring());
    assert_eq!(status_of(&found), SignatureStatus::Invalid);
}

#[test]
fn an_openssl_opaque_signature_is_valid_and_gives_its_content() {
    let found = opened(
        &fixture("smime/signed-opaque.eml"),
        Some("alice@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
    assert!(!found.security.encrypted);
}

#[test]
fn an_openssl_signature_without_certificates_needs_a_held_one() {
    let message = fixture("smime/signed-nocerts.eml");
    let found = opened(&message, Some("alice@example.com"), &openssl_ring());
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    let found = opened(&message, Some("alice@example.com"), &Ring::new());
    assert_eq!(status_of(&found), SignatureStatus::UnknownKey);
    assert!(found.learned.is_none());
    // The content is still shown.
    assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
}

#[test]
fn an_openssl_signature_from_an_unheld_certificate_is_untrusted_and_learned() {
    let found = opened(
        &fixture("smime/signed-detached.eml"),
        Some("alice@example.com"),
        &Ring::new(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    let learned = found
        .learned
        .expect("the certificate that came with the signature");
    assert_eq!(learned.fingerprint, cert_only("alice").fingerprint);
    // The CA that came with it rides along.
    assert!(learned.public.len() > cert_only("alice").public.len());
}

#[test]
fn an_openssl_sha1_signature_is_read() {
    let found = opened(
        &fixture("smime/signed-sha1.eml"),
        Some("alice@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Valid);
}

#[test]
fn openssl_ecdsa_signatures_are_valid() {
    let found = opened(
        &fixture("smime/signed-p256.eml"),
        Some("carol@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
    let found = opened(
        &fixture("smime/signed-p384.eml"),
        Some("dave@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    // Held for somebody else.
    let found = opened(
        &fixture("smime/signed-p256.eml"),
        Some("dave@example.com"),
        &openssl_ring(),
    );
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
}

#[test]
fn every_openssl_content_encryption_is_opened() {
    for name in [
        "enveloped-cbc256",
        "enveloped-cbc128",
        "enveloped-oaep",
        "enveloped-gcm256",
        "enveloped-gcm128",
    ] {
        let found = opened(&fixture(&format!("smime/{name}.eml")), None, &alice_only());
        assert!(
            found.security.encrypted && found.security.decrypted,
            "{name}"
        );
        assert_eq!(
            found.entity.as_deref(),
            Some(inner_txt().as_slice()),
            "{name}"
        );
        assert!(found.security.signature.is_none(), "{name}");
    }
}

/// OpenSSL's key agreement envelopes: its default KDF is SHA-1, and
/// `-keyid`, `ecdh_kdf_md` and `ecdh_cofactor_mode` change what is read.
#[test]
fn every_openssl_key_agreement_envelope_is_opened() {
    for (name, reader) in [
        ("enveloped-ec-p256", "carol"),
        ("enveloped-ec-p384", "dave"),
        ("enveloped-ec-sha256kdf", "carol"),
        ("enveloped-ec-sha384kdf", "dave"),
        ("enveloped-ec-gcm", "carol"),
        ("enveloped-ec-keyid", "carol"),
        ("enveloped-ec-cofactor", "carol"),
    ] {
        let ring = Ring::new().own(&person(reader));
        let found = opened(&fixture(&format!("smime/{name}.eml")), None, &ring);
        assert!(
            found.security.encrypted && found.security.decrypted,
            "{name}"
        );
        assert_eq!(
            found.entity.as_deref(),
            Some(inner_txt().as_slice()),
            "{name}"
        );
    }
}

#[test]
fn an_openssl_envelope_to_rsa_and_ec_recipients_opens_for_each() {
    let message = fixture("smime/enveloped-mixed.eml");
    for reader in ["alice", "carol", "dave"] {
        let found = opened(&message, None, &Ring::new().own(&person(reader)));
        assert!(found.security.decrypted, "{reader}");
        assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
    }
    // Bob was not a recipient.
    let found = opened(&message, None, &Ring::new().own(&person("bob")));
    assert!(found.security.encrypted && !found.security.decrypted);
}

#[test]
fn an_openssl_key_agreement_envelope_is_for_its_recipient_only() {
    let message = fixture("smime/enveloped-ec-p256.eml");
    // Dave's P-384 key, alice's RSA key.
    for stranger in ["dave", "alice"] {
        let found = opened(&message, None, &Ring::new().own(&person(stranger)));
        assert!(
            found.security.encrypted && !found.security.decrypted,
            "{stranger}"
        );
    }
    // Carol's certificate with grace's P-256 key.
    let impostor = KeyMaterial {
        secret: person("grace").secret,
        ..person("carol")
    };
    let found = opened(&message, None, &Ring::new().own(&impostor));
    assert!(found.security.encrypted && !found.security.decrypted);
}

#[test]
fn an_openssl_envelope_is_for_its_recipients_only() {
    let message = fixture("smime/enveloped-cbc256.eml");
    // Both alice and bob were recipients.
    let bob = person("bob");
    let found = opened(&message, None, &Ring::new().own(&bob));
    assert!(found.security.decrypted);
    // Only alice was a recipient of this one.
    let message = fixture("smime/enveloped-cbc128.eml");
    let found = opened(&message, None, &Ring::new().own(&bob));
    assert!(found.security.encrypted && !found.security.decrypted);
    assert_eq!(found.entity, None);
}

#[test]
fn an_openssl_signed_then_enveloped_message_is_opened_and_checked() {
    let message = fixture("smime/signed-enveloped.eml");
    let found = opened(&message, Some("alice@example.com"), &openssl_ring());
    assert!(found.security.encrypted && found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    // The shown entity is the signed content, not the signature wrapper.
    assert_eq!(found.entity.as_deref(), Some(inner_txt().as_slice()));
    // Bob alone, who holds nobody's certificate: opened, signer unheld.
    let bob = person("bob");
    let found = opened(&message, Some("alice@example.com"), &Ring::new().own(&bob));
    assert!(found.security.decrypted);
    assert_eq!(status_of(&found), SignatureStatus::Untrusted);
    assert!(found.learned.is_some());
}

#[test]
fn an_openssl_message_with_bare_line_feeds_is_still_checked() {
    let crlf = fixture_text("smime/signed-detached.eml");
    let lf = crlf.replace("\r\n", "\n");
    let found = opened(lf.as_bytes(), Some("alice@example.com"), &openssl_ring());
    assert_eq!(status_of(&found), SignatureStatus::Valid);
}

fn algorithm_ring() -> Ring {
    let mut ring = openssl_ring();
    for name in ["henry", "ivy", "jules"] {
        ring = ring.trusted(&cert_only(name));
    }
    ring
}

#[test]
fn openssl_ed25519_p521_and_pss_signatures_are_valid() {
    for (file, signer) in [
        ("signed-ed25519", "henry"),
        ("signed-p521", "ivy"),
        ("signed-pss", "alice"),
    ] {
        let found = opened(
            &fixture(&format!("smime/{file}.eml")),
            Some(&format!("{signer}@example.com")),
            &algorithm_ring(),
        );
        assert_eq!(status_of(&found), SignatureStatus::Valid, "{file}");
        assert_eq!(
            found.entity.as_deref(),
            Some(inner_txt().as_slice()),
            "{file}"
        );
    }
}

#[test]
fn a_changed_ed25519_p521_or_pss_signature_input_is_invalid() {
    for (file, signer) in [
        ("signed-ed25519", "henry"),
        ("signed-p521", "ivy"),
        ("signed-pss", "alice"),
    ] {
        let text = fixture_text(&format!("smime/{file}.eml")).replace("Hello Bob", "Hello Eve");
        let found = opened(
            text.as_bytes(),
            Some(&format!("{signer}@example.com")),
            &algorithm_ring(),
        );
        assert_eq!(status_of(&found), SignatureStatus::Invalid, "{file}");
    }
}

#[test]
fn an_algorithm_this_build_cannot_check_names_itself() {
    for (file, signer, named) in [
        ("signed-brainpool", "jules", "curve"),
        ("signed-pss-mgf", "alice", "MGF1"),
    ] {
        let found = opened(
            &fixture(&format!("smime/{file}.eml")),
            Some(&format!("{signer}@example.com")),
            &algorithm_ring(),
        );
        let signature = found.security.signature.unwrap();
        assert_eq!(signature.status, SignatureStatus::Unsupported, "{file}");
        let note = signature.note.unwrap_or_default();
        assert!(note.contains(named), "{file}: {note}");
    }
}

#[test]
fn openssl_p521_key_agreement_envelopes_are_opened() {
    let ring = Ring::new().own(&person("ivy"));
    for name in ["enveloped-ec-p521", "enveloped-ec-sha512kdf"] {
        let found = opened(&fixture(&format!("smime/{name}.eml")), None, &ring);
        assert!(
            found.security.encrypted && found.security.decrypted,
            "{name}"
        );
        assert_eq!(
            found.entity.as_deref(),
            Some(inner_txt().as_slice()),
            "{name}"
        );
    }
}

#[test]
fn a_p521_key_signs_and_receives() {
    let ivy = person("ivy");
    let signed = protect(Some(&ivy), &[], &inner()).unwrap();
    let ring = Ring::new().trusted(&public_only(&ivy));
    let found = opened(&signed, Some("ivy@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    let message = protect(None, &[&ivy], &inner()).unwrap();
    let found = opened(&message, None, &Ring::new().own(&ivy));
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn a_key_this_build_cannot_use_is_refused_with_its_reason() {
    // Ed25519 signatures are checked, not made: the private key is refused.
    let data = [fixture("smime/henry.pem"), fixture("smime/henry.key")].concat();
    let error = crypto().import(&data, None).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unsupported(text) if text.contains("Ed25519")),
        "{error:?}"
    );
    let data = [fixture("smime/jules.pem"), fixture("smime/jules.key")].concat();
    let error = crypto().import(&data, None).unwrap_err();
    assert!(
        matches!(&error, CryptoError::Unsupported(text) if text.contains("P-256")),
        "{error:?}"
    );
    // An Ed25519 certificate has no key agreement: it cannot receive.
    let error = protect(None, &[&cert_only("henry")], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

#[test]
fn a_signer_whose_certificate_only_signs_reads_the_message_with_the_other_one() {
    // Frank signs with one certificate and receives with another: alice's
    // stands for the second.
    let (signing, receiving, bob) = (person("frank"), person("alice"), person("bob"));
    let message = protect(Some(&signing), &[&bob, &receiving], &inner()).unwrap();
    for reader in [&bob, &receiving] {
        let ring = Ring::new().own(reader).trusted(&public_only(&signing));
        let found = opened(&message, Some("frank@example.com"), &ring);
        assert!(found.security.decrypted);
        assert_eq!(status_of(&found), SignatureStatus::Valid);
    }
}

#[test]
fn a_recipient_cannot_be_hidden_in_an_smime_message() {
    let (alice, bob) = (person("alice"), person("bob"));
    let error = crypto()
        .protect(&Protect {
            scheme: CryptoScheme::Smime,
            entity: &inner(),
            sign: None,
            encrypt_to: &[alice.public.as_slice()],
            hidden_to: &[bob.public.as_slice()],
            inline: false,
        })
        .unwrap_err();
    assert!(matches!(error, CryptoError::Unsupported(_)), "{error:?}");
}

#[test]
fn a_certificate_says_whether_it_signs_or_receives() {
    let table = [
        ("alice", true, true),
        ("carol", true, true),
        ("frank", true, false),
        ("grace", true, false),
        ("henry", true, false),
        // A curve this build cannot use.
        ("jules", false, false),
    ];
    for (name, sign, encrypt) in table {
        let usage = crypto().certificate_usage(&cert_only(name).public).unwrap();
        assert_eq!((usage.sign, usage.encrypt), (sign, encrypt), "{name}");
    }
}

// ---------------------------------------------------------------------------
// BER
// ---------------------------------------------------------------------------

#[test]
fn a_signed_message_in_ber_is_checked() {
    let message = ber_fixture("signed-opaque-ber");
    let ring = Ring::new().trusted(&cert_only("alice"));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn a_changed_message_signed_in_ber_is_invalid() {
    let message = String::from_utf8(with_signature(indefinite))
        .unwrap()
        .replace("Hello Bob", "Hello Eve");
    let ring = Ring::new().trusted(&cert_only("alice"));
    let found = opened(message.as_bytes(), Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Invalid);
}

#[test]
fn envelopes_in_ber_are_opened() {
    let ring = Ring::new().own(&person("alice"));
    for name in ["enveloped-cbc256-ber", "enveloped-gcm256-ber"] {
        let found = opened(&ber_fixture(name), None, &ring);
        assert!(found.security.decrypted, "{name}");
        assert_eq!(found.entity.as_deref(), Some(inner().as_slice()), "{name}");
    }
}

/// A fixture whose structure has an indefinite length (`30 80`).
fn ber_fixture(name: &str) -> Vec<u8> {
    let message = fixture_text(&format!("smime/{name}.eml"));
    let (_, body) = split(message.as_bytes());
    assert!(body.trim_start().starts_with("MIAG"), "{name}");
    message.into_bytes()
}

/// `der` with the length of every constructed element indefinite.
fn indefinite(mut der: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let [tag, first, rest @ ..] = der {
        let octets = if *first < 0x80 {
            0
        } else {
            usize::from(first & 0x7F)
        };
        let length = if octets == 0 {
            usize::from(*first)
        } else {
            rest[..octets]
                .iter()
                .fold(0, |length, octet| length << 8 | usize::from(*octet))
        };
        let (value, after) = rest[octets..].split_at(length);
        if tag & 0x20 == 0 {
            out.extend_from_slice(&der[..2 + octets + length]);
        } else {
            out.extend_from_slice(&[*tag, 0x80]);
            out.extend(indefinite(value));
            out.extend_from_slice(&[0, 0]);
        }
        der = after;
    }
    out
}

/// `signed-detached.eml` with its signature replaced by what `change` makes
/// of it.
fn with_signature(change: impl Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let text = fixture_text("smime/signed-detached.eml");
    let (before, rest) = text.split_once("\nMII").expect("a signature");
    let (signature, after) = rest.split_once("\n--").expect("a boundary");
    let changed = base64::engine::general_purpose::STANDARD
        .encode(change(&der_of(&format!("MII{signature}"))));
    format!("{before}\n{changed}\n--{after}").into_bytes()
}

#[test]
fn signed_attributes_sent_in_ber_are_checked_over_their_der() {
    let message = with_signature(indefinite);
    let ring = Ring::new().trusted(&cert_only("alice"));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Valid);
}

#[test]
fn a_message_whose_signature_is_unreadable_still_shows_its_content() {
    let message = with_signature(|der| der[..der.len() / 2].to_vec());
    let ring = Ring::new().trusted(&cert_only("alice"));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(status_of(&found), SignatureStatus::Invalid);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn inline_protection_is_not_an_smime_thing() {
    let alice = person("alice");
    let sign = stored(&alice);
    let error = crypto()
        .protect(&Protect {
            scheme: CryptoScheme::Smime,
            entity: &inner(),
            sign: Some(&sign),
            encrypt_to: &[],
            hidden_to: &[],
            inline: true,
        })
        .unwrap_err();
    assert!(matches!(error, CryptoError::Unsupported(_)), "{error:?}");
}
