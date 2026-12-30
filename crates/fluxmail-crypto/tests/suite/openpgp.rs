//! OpenPGP: key import, generation, PGP/MIME protection both ways, inline
//! PGP, Autocrypt. Messages made by this crate are opened by this crate;
//! messages made by GnuPG are read from `tests/fixtures/pgp`.

use fluxmail_engine::{
    Crypto, CryptoError, Generate, KeyMaterial, Protect, ProtectFile, Revoke, StoredKey,
    Unprotected,
};
use fluxmail_proto::{
    CryptoScheme, KeyAlgorithm, KeyRevocationReason, OpenPgpVersion, SecretKeyFormat,
    SignatureStatus,
};

use crate::ring::{
    NOW, Ring, crypto, crypto_at, fixture, fixture_text, import_one, inner, public_only, split,
    stored,
};

fn generate(name: &str, address: &str) -> KeyMaterial {
    crypto()
        .generate(&Generate {
            scheme: CryptoScheme::OpenPgp,
            name,
            address,
            algorithm: None,
            expires_in_days: None,
            version: OpenPgpVersion::V4,
        })
        .unwrap()
}

fn alice() -> KeyMaterial {
    generate("Alice Example", "alice@example.com")
}

fn bob() -> KeyMaterial {
    generate("Bob Example", "bob@example.com")
}

fn protect(
    sign: Option<&KeyMaterial>,
    encrypt_to: &[&KeyMaterial],
    entity: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let sign = sign.map(stored);
    let publics: Vec<&[u8]> = encrypt_to.iter().map(|key| key.public.as_slice()).collect();
    crypto().protect(&Protect {
        scheme: CryptoScheme::OpenPgp,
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

fn signature_of(found: &Unprotected) -> fluxmail_proto::Signature {
    found.security.signature.clone().expect("a signature")
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

#[test]
fn a_generated_key_describes_itself() {
    let key = alice();
    assert_eq!(key.scheme, CryptoScheme::OpenPgp);
    assert_eq!(key.addresses, ["alice@example.com"]);
    assert_eq!(key.names, ["Alice Example <alice@example.com>"]);
    assert_eq!(key.created, NOW);
    assert_eq!(key.expires, None);
    assert!(key.fingerprint.len() >= 40);
    assert!(
        key.fingerprint
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
    );
    let secret = key.secret.as_deref().expect("a secret part");
    assert!(secret.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK-----"));
    // The public part is binary, not armor.
    assert!(!key.public.starts_with(b"-----"));
}

#[test]
fn a_generated_key_survives_an_import_of_either_part() {
    let key = alice();
    let from_public = import_one(&key.public, None);
    assert_eq!(from_public.fingerprint, key.fingerprint);
    assert_eq!(from_public.secret, None);
    let from_secret = import_one(key.secret.as_deref().unwrap().as_bytes(), None);
    assert_eq!(from_secret.fingerprint, key.fingerprint);
    assert!(from_secret.secret.is_some());
    assert_eq!(from_secret.public, key.public);
}

#[test]
fn two_generated_keys_differ() {
    assert_ne!(alice().fingerprint, alice().fingerprint);
}

#[test]
fn an_armored_public_key_is_imported_with_its_metadata() {
    let key = import_one(&fixture("pgp/alice.pub.asc"), None);
    assert_eq!(key.scheme, CryptoScheme::OpenPgp);
    assert_eq!(key.fingerprint, fixture_text("pgp/alice.fpr").trim());
    assert_eq!(key.addresses, ["alice@example.com"]);
    assert_eq!(key.names, ["Alice Example <alice@example.com>"]);
    assert_eq!(key.expires, None);
    assert!(key.created > 1_700_000_000 && key.created <= NOW);
    assert_eq!(key.secret, None);
}

#[test]
fn a_binary_public_key_is_the_same_key() {
    let armored = import_one(&fixture("pgp/alice.pub.asc"), None);
    let binary = import_one(&fixture("pgp/alice.pub.gpg"), None);
    assert_eq!(binary.fingerprint, armored.fingerprint);
    assert_eq!(binary.public, armored.public);
}

#[test]
fn a_keyring_gives_one_entry_per_key() {
    let keys = crypto().import(&fixture("pgp/ring.pub.asc"), None).unwrap();
    let mut addresses: Vec<&str> = keys
        .iter()
        .flat_map(|key| key.addresses.iter().map(String::as_str))
        .collect();
    addresses.sort_unstable();
    assert_eq!(
        addresses,
        ["alice@example.com", "bob@example.com", "carol@example.com"]
    );
    assert!(keys.iter().all(|key| key.secret.is_none()));
}

#[test]
fn an_unprotected_secret_key_is_imported_with_both_parts() {
    let key = import_one(&fixture("pgp/alice.sec.asc"), None);
    assert_eq!(key.fingerprint, fixture_text("pgp/alice.fpr").trim());
    assert!(
        key.secret
            .as_deref()
            .unwrap()
            .contains("BEGIN PGP PRIVATE KEY BLOCK")
    );
    // The public part is what the public export holds.
    assert_eq!(
        key.public,
        import_one(&fixture("pgp/alice.pub.asc"), None).public
    );
}

#[test]
fn a_protected_secret_key_needs_its_passphrase() {
    let data = fixture("pgp/carol.sec.asc");
    assert!(matches!(
        crypto().import(&data, None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().import(&data, Some("wrong")),
        Err(CryptoError::WrongPassphrase)
    ));
}

#[test]
fn a_protected_secret_key_is_stored_unprotected() {
    let key = import_one(&fixture("pgp/carol.sec.asc"), Some("correct horse"));
    assert_eq!(key.fingerprint, fixture_text("pgp/carol.fpr").trim());
    let secret = key.secret.clone().expect("a secret part");
    // Importing the stored form again needs no passphrase.
    let again = import_one(secret.as_bytes(), None);
    assert_eq!(again.fingerprint, key.fingerprint);
    // And it signs.
    let signed = protect(Some(&key), &[], &inner()).unwrap();
    let ring = Ring::new().held(&public_only(&key));
    let found = opened(&signed, Some("carol@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
}

#[test]
fn a_public_key_ignores_a_passphrase() {
    let key = import_one(&fixture("pgp/alice.pub.asc"), Some("unneeded"));
    assert_eq!(key.fingerprint, fixture_text("pgp/alice.fpr").trim());
}

#[test]
fn an_rsa_key_is_imported() {
    let key = import_one(&fixture("pgp/bob.sec.asc"), None);
    assert_eq!(key.addresses, ["bob@example.com"]);
    assert!(key.secret.is_some());
}

#[test]
fn garbage_is_not_a_key() {
    assert!(matches!(
        crypto().import(b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nnot a key\n-----END PGP PUBLIC KEY BLOCK-----\n", None),
        Err(CryptoError::Malformed(_))
    ));
    assert!(crypto().import(b"", None).is_err());
    assert!(crypto().import(&[0x99, 0x00, 0x01, 0x04], None).is_err());
}

#[test]
fn an_exported_key_is_armored_and_imports_back() {
    let key = alice();
    let armored = crypto().export(CryptoScheme::OpenPgp, &key.public).unwrap();
    assert!(armored.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
    assert!(
        armored
            .trim_end()
            .ends_with("-----END PGP PUBLIC KEY BLOCK-----")
    );
    assert!(!armored.contains("PRIVATE"));
    assert_eq!(
        import_one(armored.as_bytes(), None).fingerprint,
        key.fingerprint
    );
}

// ---------------------------------------------------------------------------
// Signing
// ---------------------------------------------------------------------------

#[test]
fn a_signed_entity_is_multipart_signed_with_a_detached_signature() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let (head, body) = split(&signed);
    assert!(
        head.starts_with("Content-Type: multipart/signed;"),
        "{head}"
    );
    assert!(head.contains("protocol=\"application/pgp-signature\""));
    assert!(head.contains("micalg=pgp-sha"));
    assert!(body.contains("Content-Type: application/pgp-signature"));
    assert!(body.contains("-----BEGIN PGP SIGNATURE-----"));
    assert!(!body.contains("-----BEGIN PGP MESSAGE-----"));
    // The signed part is the entity itself.
    assert!(body.contains("Hello Bob,\r\nthis is the plain text.\r\n"));
    assert!(!signed.windows(2).any(|pair| pair == b"\n\n"));
}

#[test]
fn a_signature_from_a_trusted_key_is_valid() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert!(!found.security.encrypted);
    assert!(!found.security.decrypted);
    assert_eq!(found.security.scheme, CryptoScheme::OpenPgp);
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Valid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
    assert_eq!(
        signature.signer.as_deref(),
        Some("Alice Example <alice@example.com>")
    );
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    assert!(found.learned.is_none());
}

#[test]
fn a_signature_from_a_key_the_person_never_verified_is_unverified() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let alice_public = public_only(&alice);
    let ring = Ring::new().held(&alice_public).unverified(&alice_public);
    let found = opened(&signed, Some("alice@example.com"), &ring);
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Unverified);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    // The same key held for another address is untrusted, verified or not.
    let found = opened(&signed, Some("mallory@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
}

#[test]
fn a_signed_entity_with_bare_line_feeds_is_signed_as_crlf() {
    let alice = alice();
    let lf = b"Content-Type: text/plain\n\nline one  \nline two\n";
    let signed = protect(Some(&alice), &[], lf).unwrap();
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    // Canonical form: CRLF, no trailing blanks.
    assert_eq!(
        found.entity.as_deref(),
        Some(b"Content-Type: text/plain\r\n\r\nline one\r\nline two\r\n".as_slice())
    );
}

#[test]
fn a_changed_entity_is_an_invalid_signature() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let text = String::from_utf8(signed)
        .unwrap()
        .replace("plain text", "plain TEXT");
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(text.as_bytes(), Some("alice@example.com"), &ring);
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Invalid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
}

#[test]
fn a_signature_from_an_unknown_key_is_unknown() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    let found = opened(&signed, Some("alice@example.com"), &Ring::new());
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::UnknownKey);
    // The issuer is still named, for display.
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
    // The entity is shown regardless.
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn a_valid_signature_from_a_key_not_held_for_the_sender_is_untrusted() {
    let alice = alice();
    let signed = protect(Some(&alice), &[], &inner()).unwrap();
    // Known by fingerprint only: it came with the message.
    let ring = Ring::new().known(&public_only(&alice));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
    // Held, but for somebody else's address.
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&signed, Some("mallory@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
    // No sender at all.
    let found = opened(&signed, None, &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
}

#[test]
fn a_signature_by_another_key_than_the_trusted_one_is_not_valid() {
    let alice = alice();
    let mallory = generate("Mallory", "alice@example.com");
    let signed = protect(Some(&mallory), &[], &inner()).unwrap();
    // The engine trusts alice's key for that address, the message says mallory.
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::UnknownKey);
}

#[test]
fn a_signed_entity_must_be_seven_bit() {
    let alice = alice();
    let entity = "Content-Type: text/plain; charset=utf-8\r\n\r\nGr\u{fc}\u{df}e\r\n";
    let error = protect(Some(&alice), &[], entity.as_bytes()).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn signing_needs_the_secret_part() {
    let alice = alice();
    let public = public_only(&alice);
    let error = protect(Some(&public), &[], &inner()).unwrap_err();
    assert!(
        matches!(error, CryptoError::Unusable(_) | CryptoError::Malformed(_)),
        "{error:?}"
    );
}

// ---------------------------------------------------------------------------
// Encryption
// ---------------------------------------------------------------------------

#[test]
fn an_encrypted_entity_is_multipart_encrypted() {
    let (alice, bob) = (alice(), bob());
    let encrypted = protect(None, &[&bob, &alice], &inner()).unwrap();
    let (head, body) = split(&encrypted);
    assert!(
        head.starts_with("Content-Type: multipart/encrypted;"),
        "{head}"
    );
    assert!(head.contains("protocol=\"application/pgp-encrypted\""));
    assert!(body.contains("Content-Type: application/pgp-encrypted"));
    assert!(body.contains("Version: 1"));
    assert!(body.contains("-----BEGIN PGP MESSAGE-----"));
    // Nothing of the content shows.
    assert!(!body.contains("plain text"));
}

#[test]
fn every_recipient_opens_an_encrypted_entity() {
    let (alice, bob) = (alice(), bob());
    let encrypted = protect(None, &[&bob, &alice], &inner()).unwrap();
    for reader in [&alice, &bob] {
        let ring = Ring::new().own(reader);
        let found = opened(&encrypted, Some("alice@example.com"), &ring);
        assert!(found.security.encrypted);
        assert!(found.security.decrypted);
        assert_eq!(found.security.signature, None);
        assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    }
}

#[test]
fn a_stranger_cannot_open_an_encrypted_entity() {
    let (alice, bob) = (alice(), bob());
    let carol = generate("Carol", "carol@example.com");
    let encrypted = protect(None, &[&bob, &alice], &inner()).unwrap();
    let ring = Ring::new().own(&carol);
    let found = opened(&encrypted, None, &ring);
    assert_eq!(found.security.scheme, CryptoScheme::OpenPgp);
    assert!(found.security.encrypted);
    assert!(!found.security.decrypted);
    assert_eq!(found.security.signature, None);
    assert_eq!(found.entity, None);
}

#[test]
fn nobody_with_a_secret_key_cannot_open_an_encrypted_entity() {
    let bob = bob();
    let encrypted = protect(None, &[&bob], &inner()).unwrap();
    let found = opened(&encrypted, None, &Ring::new());
    assert!(found.security.encrypted);
    assert!(!found.security.decrypted);
    assert_eq!(found.entity, None);
}

#[test]
fn a_public_only_own_key_does_not_open_anything() {
    let bob = bob();
    let encrypted = protect(None, &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&public_only(&bob));
    let found = opened(&encrypted, None, &ring);
    assert!(!found.security.decrypted);
}

#[test]
fn an_eight_bit_entity_can_be_encrypted() {
    let bob = bob();
    let entity = "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nGr\u{fc}\u{df}e\r\n";
    let encrypted = protect(None, &[&bob], entity.as_bytes()).unwrap();
    assert!(encrypted.is_ascii());
    let ring = Ring::new().own(&bob);
    let found = opened(&encrypted, None, &ring);
    assert_eq!(found.entity.as_deref(), Some(entity.as_bytes()));
}

#[test]
fn a_large_entity_round_trips() {
    let bob = bob();
    let mut entity =
        b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n"
            .to_vec();
    for line in 0..20_000 {
        entity.extend_from_slice(format!("{line:0>70}\r\n").as_bytes());
    }
    let encrypted = protect(None, &[&bob], &entity).unwrap();
    let ring = Ring::new().own(&bob);
    let found = opened(&encrypted, None, &ring);
    assert_eq!(found.entity.as_deref(), Some(entity.as_slice()));
}

#[test]
fn encrypting_with_nothing_to_do_is_refused() {
    let error = protect(None, &[], &inner()).unwrap_err();
    assert!(
        matches!(error, CryptoError::Malformed(_) | CryptoError::Unusable(_)),
        "{error:?}"
    );
}

#[test]
fn a_recipient_key_that_is_not_a_key_is_refused() {
    let bob = bob();
    let publics: [&[u8]; 1] = [b"not a key"];
    let error = crypto()
        .protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &inner(),
            sign: Some(&stored(&bob)),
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
fn a_signed_and_encrypted_entity_is_one_encrypted_entity() {
    let (alice, bob) = (alice(), bob());
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let (head, body) = split(&message);
    assert!(
        head.starts_with("Content-Type: multipart/encrypted;"),
        "{head}"
    );
    assert!(!body.contains("BEGIN PGP SIGNATURE"));
}

#[test]
fn the_recipient_sees_the_signature_inside() {
    let (alice, bob) = (alice(), bob());
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.encrypted && found.security.decrypted);
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Valid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(alice.fingerprint.as_str())
    );
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn the_sender_reads_her_own_signed_and_encrypted_message() {
    let (alice, bob) = (alice(), bob());
    // Encrypted to bob only: the signer's own key is added.
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&alice);
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
    // Her own key is among the keys she holds, found by fingerprint.
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn a_decrypted_signature_by_an_unknown_key_is_unknown() {
    let (alice, bob) = (alice(), bob());
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&bob);
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::UnknownKey);
}

#[test]
fn signing_with_an_rsa_key_works_too() {
    let rsa = import_one(&fixture("pgp/bob.sec.asc"), None);
    let alice = alice();
    let message = protect(Some(&rsa), &[&alice], &inner()).unwrap();
    let ring = Ring::new().own(&alice).held(&public_only(&rsa));
    let found = opened(&message, Some("bob@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
    // And to an RSA recipient.
    let message = protect(Some(&alice), &[&rsa], &inner()).unwrap();
    let ring = Ring::new().own(&rsa).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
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
        b"Content-Type: text/html\r\n\r\n<p>hi</p>\r\n",
        b"\r\nno headers at all\r\n",
        b"",
    ] {
        assert!(open(entity, Some("a@b.c"), &ring).unwrap().is_none(), "{entity:?}");
    }
}

#[test]
fn a_multipart_signed_with_a_foreign_protocol_is_left_alone() {
    let message = b"Content-Type: multipart/signed; protocol=\"application/x-other\"; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b\r\n\r\ny\r\n--b--\r\n";
    assert!(open(message, None, &Ring::new()).unwrap().is_none());
}

// ---------------------------------------------------------------------------
// Autocrypt
// ---------------------------------------------------------------------------

#[test]
fn an_autocrypt_header_round_trips() {
    let alice = alice();
    let value = crypto()
        .autocrypt_header("alice@example.com", &alice.public, false)
        .unwrap();
    assert!(
        value.starts_with("addr=alice@example.com; keydata="),
        "{value}"
    );
    assert!(!value.contains("prefer-encrypt"));
    for line in value.split("\r\n") {
        assert!(line.len() <= 78, "{line:?}");
    }
    assert!(
        value
            .split("\r\n")
            .skip(1)
            .all(|line| line.starts_with(' '))
    );
    let parsed = crypto().autocrypt_parse(&value).unwrap();
    assert_eq!(parsed.address, "alice@example.com");
    assert!(!parsed.prefer_encrypt);
    assert_eq!(parsed.key.fingerprint, alice.fingerprint);
    assert_eq!(parsed.key.scheme, CryptoScheme::OpenPgp);
    assert_eq!(parsed.key.addresses, ["alice@example.com"]);
    assert_eq!(parsed.key.secret, None);
}

#[test]
fn an_autocrypt_header_can_prefer_encryption() {
    let alice = alice();
    let value = crypto()
        .autocrypt_header("Alice@Example.com", &alice.public, true)
        .unwrap();
    assert!(
        value.starts_with("addr=alice@example.com; prefer-encrypt=mutual; keydata="),
        "{value}"
    );
    let parsed = crypto().autocrypt_parse(&value).unwrap();
    assert!(parsed.prefer_encrypt);
    assert_eq!(parsed.address, "alice@example.com");
}

#[test]
fn an_autocrypt_key_encrypts() {
    let (alice, bob) = (alice(), bob());
    let value = crypto()
        .autocrypt_header("bob@example.com", &bob.public, true)
        .unwrap();
    let learned = crypto().autocrypt_parse(&value).unwrap();
    let message = protect(Some(&alice), &[&learned.key], &inner()).unwrap();
    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(found.entity.as_deref(), Some(inner().as_slice()));
}

#[test]
fn an_autocrypt_header_carries_the_minimal_key() {
    let key = import_one(&fixture("pgp/alice.sec.asc"), None);
    let value = crypto()
        .autocrypt_header("alice@example.com", &key.public, false)
        .unwrap();
    assert!(!value.contains("PRIVATE"));
    let parsed = crypto().autocrypt_parse(&value).unwrap();
    assert_eq!(parsed.key.fingerprint, key.fingerprint);
    // Never longer than the key it was made from.
    assert!(value.len() < key.public.len() * 2);
}

#[test]
fn an_autocrypt_header_for_a_foreign_address_is_refused_or_rewritten_for_it() {
    // Autocrypt vouches for an address the key has a user id for; asking for
    // another address either fails or yields a header for exactly that one.
    let alice = alice();
    match crypto().autocrypt_header("someone@else.example", &alice.public, false) {
        Ok(value) => {
            let parsed = crypto().autocrypt_parse(&value).unwrap();
            assert_eq!(parsed.address, "someone@else.example");
        }
        Err(error) => assert!(matches!(
            error,
            CryptoError::Malformed(_) | CryptoError::Unusable(_)
        )),
    }
}

#[test]
fn an_autocrypt_header_needs_a_real_address() {
    let alice = alice();
    for address in ["", "alice", "a b@c.d", "a@b.c; x=y"] {
        let error = crypto()
            .autocrypt_header(address, &alice.public, false)
            .unwrap_err();
        assert!(
            matches!(error, CryptoError::Malformed(_)),
            "{address:?}: {error:?}"
        );
    }
}

#[test]
fn an_autocrypt_header_made_by_gnupg_is_read() {
    let keydata = fixture_text("pgp/alice.autocrypt.keydata");
    let header = format!("addr=alice@example.com; prefer-encrypt=mutual; keydata={keydata}");
    let parsed = crypto().autocrypt_parse(&header).unwrap();
    assert_eq!(parsed.address, "alice@example.com");
    assert!(parsed.prefer_encrypt);
    assert_eq!(parsed.key.fingerprint, fixture_text("pgp/alice.fpr").trim());
    // Folded the way a mail header folds it.
    let (first, second) = keydata.split_at(40);
    let folded = format!(
        "addr=alice@example.com;\r\n prefer-encrypt=nopreference;\r\n keydata={first}\r\n {second}\r\n"
    );
    let parsed = crypto().autocrypt_parse(&folded).unwrap();
    assert!(!parsed.prefer_encrypt);
    assert_eq!(parsed.key.fingerprint, fixture_text("pgp/alice.fpr").trim());
}

#[test]
fn an_autocrypt_header_with_a_non_critical_attribute_is_read() {
    let keydata = fixture_text("pgp/alice.autocrypt.keydata");
    let header = format!("addr=alice@example.com; _note=future; keydata={keydata}");
    assert!(crypto().autocrypt_parse(&header).is_ok());
}

#[test]
fn a_broken_autocrypt_header_is_refused() {
    use base64::Engine as _;
    let keydata = fixture_text("pgp/alice.autocrypt.keydata");
    let bobs = base64::engine::general_purpose::STANDARD
        .encode(import_one(&fixture("pgp/bob.sec.asc"), None).public);
    let cases = [
        // No keydata.
        "addr=alice@example.com".to_owned(),
        // No addr.
        format!("keydata={keydata}"),
        // Critical attribute this version does not know.
        format!("addr=alice@example.com; critical=yes; keydata={keydata}"),
        // Not base64.
        "addr=alice@example.com; keydata=!!!!".to_owned(),
        // Base64 of something that is not a key.
        "addr=alice@example.com; keydata=aGVsbG8gd29ybGQ=".to_owned(),
        // A truncated key.
        format!(
            "addr=alice@example.com; keydata={}",
            keydata.split_at(keydata.len() / 2).0
        ),
        // Nothing at all.
        String::new(),
        // An attribute without a value.
        "addr=alice@example.com; keydata".to_owned(),
        format!("addr=; keydata={keydata}"),
    ];
    for header in &cases {
        assert!(crypto().autocrypt_parse(header).is_err(), "{header}");
    }
    // A key that parses is fine; the failures above are about the headers.
    assert!(
        crypto()
            .autocrypt_parse(&format!("addr=bob@example.com; keydata={bobs}"))
            .is_ok()
    );
}

#[test]
fn an_expired_key_is_described_with_its_expiry_and_refused_for_use() {
    let expired = import_one(&fixture("pgp/expired.sec.asc"), None);
    assert_eq!(expired.created, 1_577_836_800);
    assert_eq!(expired.expires, Some(1_577_836_800 + 30 * 86_400));
    let bob = bob();
    // Not to encrypt to.
    let error = protect(Some(&bob), &[&expired], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
    // Not to sign with.
    let error = protect(Some(&expired), &[], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
    // Not to advertise.
    let error = crypto()
        .autocrypt_header("expired@example.com", &expired.public, false)
        .unwrap_err();
    assert!(
        matches!(error, CryptoError::Unusable(_) | CryptoError::Malformed(_)),
        "{error:?}"
    );
}

#[test]
fn an_autocrypt_header_with_an_expired_key_is_refused() {
    use base64::Engine as _;
    let expired = import_one(&fixture("pgp/expired.pub.asc"), None);
    let keydata = base64::engine::general_purpose::STANDARD.encode(&expired.public);
    let header = format!("addr=expired@example.com; keydata={keydata}");
    assert!(crypto().autocrypt_parse(&header).is_err());
    // The same key was fine while it lasted.
    assert!(
        crypto_at(1_577_836_800 + 86_400)
            .autocrypt_parse(&header)
            .is_ok()
    );
}

#[test]
fn a_revoked_key_is_refused_for_use() {
    let revoked = import_one(&fixture("pgp/revoked.pub.asc"), None);
    assert_eq!(revoked.fingerprint, fixture_text("pgp/revoked.fpr").trim());
    let bob = bob();
    let error = protect(Some(&bob), &[&revoked], &inner()).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

// ---------------------------------------------------------------------------
// Made by GnuPG
// ---------------------------------------------------------------------------

fn gpg_ring() -> Ring {
    let alice = import_one(&fixture("pgp/alice.sec.asc"), None);
    let bob = import_one(&fixture("pgp/bob.sec.asc"), None);
    Ring::new().own(&alice).own(&bob).held(&public_only(&alice))
}

fn gpg_alice_only() -> Ring {
    let alice = import_one(&fixture("pgp/alice.sec.asc"), None);
    Ring::new().own(&alice).held(&public_only(&alice))
}

#[test]
fn a_gnupg_signature_is_valid() {
    let found = opened(
        &fixture("pgp/signed.eml"),
        Some("alice@example.com"),
        &gpg_ring(),
    );
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Valid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(fixture_text("pgp/alice.fpr").trim())
    );
    assert!(!found.security.encrypted);
    assert_eq!(
        found.entity.as_deref(),
        Some(fixture("pgp/inner.txt").as_slice())
    );
}

#[test]
fn a_gnupg_signature_over_changed_content_is_invalid() {
    let message = String::from_utf8(fixture("pgp/signed.eml"))
        .unwrap()
        .replace("Hello Bob", "Hello Eve");
    let found = opened(message.as_bytes(), Some("alice@example.com"), &gpg_ring());
    assert_eq!(signature_of(&found).status, SignatureStatus::Invalid);
}

#[test]
fn a_gnupg_signature_without_the_key_is_unknown() {
    let found = opened(
        &fixture("pgp/signed.eml"),
        Some("alice@example.com"),
        &Ring::new(),
    );
    assert_eq!(signature_of(&found).status, SignatureStatus::UnknownKey);
}

#[test]
fn every_gnupg_recipient_opens_the_message() {
    let message = fixture("pgp/encrypted.eml");
    let alice = import_one(&fixture("pgp/alice.sec.asc"), None);
    let bob = import_one(&fixture("pgp/bob.sec.asc"), None);
    for reader in [&alice, &bob] {
        let found = opened(&message, None, &Ring::new().own(reader));
        assert!(found.security.encrypted && found.security.decrypted);
        assert_eq!(
            found.entity.as_deref(),
            Some(fixture("pgp/inner.txt").as_slice())
        );
    }
    let carol = import_one(&fixture("pgp/carol.sec.asc"), Some("correct horse"));
    let found = opened(&message, None, &Ring::new().own(&carol));
    assert!(found.security.encrypted);
    assert!(!found.security.decrypted);
    assert_eq!(found.entity, None);
}

#[test]
fn a_gnupg_message_for_an_rsa_key_is_opened() {
    let message = fixture("pgp/encrypted-rsa.eml");
    let found = opened(&message, None, &gpg_ring());
    assert!(found.security.decrypted);
    assert_eq!(
        found.entity.as_deref(),
        Some(fixture("pgp/inner.txt").as_slice())
    );
    // Alice's key is not a recipient.
    let found = opened(&message, None, &gpg_alice_only());
    assert!(!found.security.decrypted);
}

#[test]
fn a_gnupg_message_with_ocb_is_opened() {
    let found = opened(&fixture("pgp/encrypted-ocb.eml"), None, &gpg_alice_only());
    assert!(found.security.decrypted);
    assert_eq!(
        found.entity.as_deref(),
        Some(fixture("pgp/inner.txt").as_slice())
    );
}

#[test]
fn a_gnupg_signed_and_encrypted_message_is_opened_and_checked() {
    let message = fixture("pgp/signed-encrypted.eml");
    let found = opened(&message, Some("alice@example.com"), &gpg_ring());
    assert!(found.security.encrypted && found.security.decrypted);
    let signature = signature_of(&found);
    assert_eq!(signature.status, SignatureStatus::Valid);
    assert_eq!(
        signature.fingerprint.as_deref(),
        Some(fixture_text("pgp/alice.fpr").trim())
    );
    assert_eq!(
        found.entity.as_deref(),
        Some(fixture("pgp/inner.txt").as_slice())
    );
    // Opened by bob, who does not hold alice's key.
    let bob = import_one(&fixture("pgp/bob.sec.asc"), None);
    let found = opened(&message, Some("alice@example.com"), &Ring::new().own(&bob));
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::UnknownKey);
}

fn text_entity(body: &[u8]) -> Vec<u8> {
    let mut entity = b"Content-Type: text/plain; charset=utf-8\r\n\r\n".to_vec();
    entity.extend_from_slice(body);
    entity
}

#[test]
fn inline_pgp_with_a_cleartext_signature_is_checked() {
    let message = text_entity(&fixture("pgp/inline-clearsigned.asc"));
    let found = opened(&message, Some("alice@example.com"), &gpg_ring());
    assert!(!found.security.encrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let (head, body) = split(&found.entity.unwrap());
    assert!(head.contains("text/plain"));
    assert!(
        body.contains("Hello Bob,\r\nthis is the plain text."),
        "{body:?}"
    );
    assert!(!body.contains("BEGIN PGP"));
}

#[test]
fn an_inline_cleartext_signature_over_changed_text_is_invalid() {
    let text = String::from_utf8(fixture("pgp/inline-clearsigned.asc"))
        .unwrap()
        .replace("Hello Bob", "Hello Eve");
    let found = opened(
        &text_entity(text.as_bytes()),
        Some("alice@example.com"),
        &gpg_ring(),
    );
    assert_eq!(signature_of(&found).status, SignatureStatus::Invalid);
}

#[test]
fn inline_pgp_encryption_is_opened() {
    let message = text_entity(&fixture("pgp/inline-encrypted.asc"));
    let found = opened(&message, None, &gpg_alice_only());
    assert!(found.security.encrypted && found.security.decrypted);
    let (_, body) = split(&found.entity.unwrap());
    assert!(
        body.contains("Hello Bob,\r\nthis is the plain text."),
        "{body:?}"
    );
    // Without the key the message stays shut.
    let found = opened(&message, None, &Ring::new());
    assert!(found.security.encrypted && !found.security.decrypted);
}

#[test]
fn inline_pgp_signed_and_encrypted_is_opened_and_checked() {
    let message = text_entity(&fixture("pgp/inline-signed-encrypted.asc"));
    let found = opened(&message, Some("alice@example.com"), &gpg_alice_only());
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
}

#[test]
fn inline_pgp_between_other_text_keeps_the_text() {
    let mut body = b"Before the block.\r\n".to_vec();
    body.extend_from_slice(&fixture("pgp/inline-encrypted.asc"));
    body.extend_from_slice(b"\r\nAfter the block.\r\n");
    let found = opened(&text_entity(&body), None, &gpg_alice_only());
    let (_, body) = split(&found.entity.unwrap());
    assert!(body.starts_with("Before the block."), "{body:?}");
    assert!(body.contains("this is the plain text."));
    assert!(body.contains("After the block."));
}

/// The verdict on `message`, which the engine opens for bob with alice's
/// key verified.
fn verdict_of(message: &[u8]) -> fluxmail_proto::Signature {
    signature_of(&opened(message, Some("alice@example.com"), &gpg_ring()))
}

#[test]
fn text_around_an_inline_signature_is_not_covered_by_it() {
    let signed = fixture_text("pgp/inline-clearsigned.asc");
    for body in [
        format!("Pay to this account instead.\r\n\r\n{signed}"),
        format!("{signed}\r\nPay to this account instead.\r\n"),
        // A second block does not vouch for the first, nor the first for it.
        format!("{signed}\r\n{signed}"),
    ] {
        let found = opened(
            &text_entity(body.as_bytes()),
            Some("alice@example.com"),
            &gpg_ring(),
        );
        let signature = signature_of(&found);
        assert_eq!(signature.status, SignatureStatus::Untrusted, "{body}");
        assert!(signature.note.is_some());
        let (_, shown) = split(&found.entity.unwrap());
        assert!(shown.contains("this is the plain text."), "{shown}");
    }
    // Blank lines say nothing.
    let blank = format!("\r\n \r\n{signed}\r\n\r\n");
    assert_eq!(
        verdict_of(&text_entity(blank.as_bytes())).status,
        SignatureStatus::Valid
    );
}

#[test]
fn text_around_an_inline_encrypted_block_is_not_covered_by_its_signature() {
    let sealed = fixture_text("pgp/inline-signed-encrypted.asc");
    let found = opened(
        &text_entity(format!("Before.\r\n{sealed}").as_bytes()),
        Some("alice@example.com"),
        &gpg_alice_only(),
    );
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
}

#[test]
fn an_unsigned_part_beside_an_inline_signature_is_not_covered_by_it() {
    let signed = fixture_text("pgp/inline-clearsigned.asc");
    let signed = format!("--m\r\nContent-Type: text/plain\r\n\r\n{signed}\r\n");
    let mixed = |first: &str, second: &str| {
        verdict_of(
            format!("Content-Type: multipart/mixed; boundary=m\r\n\r\n{first}{second}--m--\r\n")
                .as_bytes(),
        )
        .status
    };
    assert_eq!(mixed(&signed, ""), SignatureStatus::Valid);
    for other in [
        "--m\r\nContent-Type: text/plain\r\n\r\nPay to this account.\r\n",
        "--m\r\nContent-Type: text/html\r\n\r\n<p>Pay to this account.</p>\r\n",
        "--m\r\nContent-Type: application/pdf; name=\"invoice.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"invoice.pdf\"\r\n\r\n%PDF\r\n",
    ] {
        assert_eq!(mixed(other, &signed), SignatureStatus::Untrusted, "{other}");
        assert_eq!(mixed(&signed, other), SignatureStatus::Untrusted, "{other}");
    }
    // A blank text part, as some programs add, shows nothing.
    let blank = "--m\r\nContent-Type: text/plain\r\n\r\n\r\n";
    assert_eq!(mixed(&signed, blank), SignatureStatus::Valid);
    // A part that does not read as it says shows what a lenient reader
    // makes of it.
    for other in [
        "--m\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\n\
         !!Pay to this account.\r\n",
        "--m\r\nContent-Type: multipart/mixed; boundary=none\r\n\r\nPay to this account.\r\n",
    ] {
        assert_eq!(mixed(&signed, other), SignatureStatus::Untrusted, "{other}");
    }
    // A last part whose multipart is never closed is shown too.
    let open_ended = opened(
        format!(
            "Content-Type: multipart/mixed; boundary=m\r\n\r\n{signed}\
             --m\r\nContent-Type: text/html\r\n\r\n<p>Pay to this account.</p>\r\n"
        )
        .as_bytes(),
        Some("alice@example.com"),
        &gpg_ring(),
    );
    assert_eq!(signature_of(&open_ended).status, SignatureStatus::Untrusted);
    let shown = open_ended.entity.unwrap();
    assert!(String::from_utf8_lossy(&shown).contains("Pay to this account."));
}

#[test]
fn headers_outside_parts_protected_in_place_are_not_passed_on() {
    let sealed = fixture_text("pgp/inline-encrypted.asc");
    let message = format!(
        "Subject: written on the way\r\n\
         Autocrypt-Gossip: addr=carol@example.org; keydata=forged\r\n\
         Content-Type: multipart/mixed; boundary=m; hp=\"cipher\"\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\n{sealed}\r\n--m--\r\n"
    );
    let found = opened(message.as_bytes(), None, &gpg_alice_only());
    assert!(found.security.decrypted);
    let entity = found.entity.unwrap();
    let (head, body) = split(&entity);
    assert_eq!(
        head.trim_end(),
        "Content-Type: multipart/mixed; boundary=\"m\""
    );
    assert!(body.contains("this is the plain text."), "{body}");
}

#[test]
fn a_part_that_could_read_two_ways_is_not_covered_by_a_signature() {
    let signed = fixture_text("pgp/inline-clearsigned.asc");
    // The walk reads the first field, the mail parser the second.
    let message = format!(
        "Content-Type: multipart/mixed; boundary=m\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\n{signed}\r\n\
         --m\r\nContent-Type: multipart/mixed; boundary=i\r\nContent-Type: text/html\r\n\r\n\
         --i\r\nContent-Type: text/plain\r\n\r\n\r\n--i--\r\n\r\n--m--\r\n"
    );
    assert_eq!(
        verdict_of(message.as_bytes()).status,
        SignatureStatus::Untrusted
    );
}

#[test]
fn no_header_of_a_part_inside_a_signed_in_place_message_is_passed_on() {
    let signed = fixture_text("pgp/inline-clearsigned.asc");
    let message = format!(
        "Content-Type: multipart/mixed; boundary=m\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\n{signed}\r\n\
         --m\r\nContent-Type: multipart/alternative; boundary=i\r\nX-Note: unsigned words\r\n\r\n\
         --i\r\nContent-Type: text/plain\r\n\
         Content-Disposition: attachment; filename=\"Pay to this account.txt\"\r\n\r\n\r\n\
         --i--\r\n\r\n--m--\r\n"
    );
    let found = opened(message.as_bytes(), Some("alice@example.com"), &gpg_ring());
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let entity = String::from_utf8(found.entity.unwrap()).unwrap();
    assert!(!entity.contains("unsigned words"), "{entity}");
    assert!(!entity.contains("Pay to this account"), "{entity}");
}

#[test]
fn a_multipart_of_nothing_but_text_no_key_opens_shows_nothing() {
    let sealed = fixture_text("pgp/inline-encrypted.asc");
    let message = format!(
        "Content-Type: multipart/mixed; boundary=m\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\n{sealed}\r\n--m--\r\n"
    );
    let found = opened(message.as_bytes(), None, &Ring::new());
    assert!(found.security.encrypted && !found.security.decrypted);
    assert_eq!(found.entity, None);
}

#[test]
fn an_encrypted_message_that_was_cut_short_is_one_still() {
    let head = "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; \
                boundary=e\r\n\r\n--e\r\nContent-Type: application/pgp-encrypted\r\n\r\n\
                Version: 1\r\n";
    for cut in [
        "",
        "--e\r\nContent-Type: application/octet-stream\r\n\r\n",
        "--e\r\nContent-Type: application/octet-stream\r\n\r\n\
         -----BEGIN PGP MESSAGE-----\r\n\r\nhF4DqzOD",
    ] {
        let found = opened(format!("{head}{cut}").as_bytes(), None, &gpg_alice_only());
        assert!(found.security.encrypted, "{cut}");
        assert!(!found.security.decrypted, "{cut}");
        assert_eq!(found.entity, None, "{cut}");
    }
}

#[test]
fn a_message_with_an_unreadable_signature_is_not_said_to_have_changed() {
    let message = b"Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; \
                    boundary=s\r\n\r\n--s\r\nContent-Type: text/plain\r\n\r\nstill readable\r\n\
                    --s\r\nContent-Type: application/pgp-signature\r\n\r\nnot a signature\r\n\
                    --s--\r\n";
    let found = opened(message, Some("alice@example.com"), &Ring::new());
    assert_eq!(signature_of(&found).status, SignatureStatus::Unsupported);
    let entity = found.entity.unwrap();
    assert!(String::from_utf8_lossy(&entity).contains("still readable"));
}

#[test]
fn a_file_signed_by_the_signer_of_the_text_keeps_the_message_valid() {
    use base64::Engine as _;
    let (alice, bob) = (alice(), bob());
    let text = protect_inline(Some(&alice), &[&bob], TEXT).unwrap();
    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let status = |signer: Option<&KeyMaterial>| {
        let file = protect_file(signer, &[&bob], b"contents").unwrap();
        let mut message = b"Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\n".to_vec();
        message.extend_from_slice(&text);
        message.extend_from_slice(
            format!(
                "\r\n--m\r\nContent-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=\"a.txt.pgp\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n{}\r\n--m--\r\n",
                base64::engine::general_purpose::STANDARD.encode(file)
            )
            .as_bytes(),
        );
        signature_of(&opened(&message, Some("alice@example.com"), &ring)).status
    };
    assert_eq!(status(Some(&alice)), SignatureStatus::Valid);
    assert_eq!(status(None), SignatureStatus::Untrusted);
    assert_eq!(status(Some(&bob)), SignatureStatus::Untrusted);
}

#[test]
fn a_base64_encoded_inline_body_is_decoded_first() {
    use base64::Engine as _;
    let armored = fixture("pgp/inline-encrypted.asc");
    let encoded = base64::engine::general_purpose::STANDARD.encode(&armored);
    let mut message =
        b"Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
            .to_vec();
    for chunk in encoded.as_bytes().chunks(76) {
        message.extend_from_slice(chunk);
        message.extend_from_slice(b"\r\n");
    }
    let found = opened(&message, None, &gpg_alice_only());
    assert!(found.security.decrypted);
}

#[test]
fn stored_keys_are_not_confused_by_extra_entries() {
    // The ring may hold many keys; only the right one opens the message.
    let (alice, bob) = (alice(), bob());
    let others: Vec<KeyMaterial> = (0..3)
        .map(|n| generate("Other", &format!("o{n}@example.com")))
        .collect();
    let message = protect(Some(&alice), &[&bob], &inner()).unwrap();
    let mut ring = Ring::new();
    for other in &others {
        ring = ring.own(other).held(&public_only(other));
    }
    let ring = ring.own(&bob).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
}

#[test]
fn stored_key_debug_output_hides_secrets() {
    let key = alice();
    let text = format!(
        "{:?} {:?}",
        key,
        StoredKey {
            public: key.public.clone(),
            secret: key.secret.clone()
        }
    );
    assert!(!text.contains("PRIVATE KEY"));
    assert!(text.contains("<redacted>"));
}

// ---------------------------------------------------------------------------
// Inline PGP made here
// ---------------------------------------------------------------------------

const TEXT: &[u8] =
    b"Content-Type: text/plain; charset=utf-8\r\n\r\nHello Bob,\r\n- a dashed line\r\nthe end.\r\n";

fn protect_inline(
    sign: Option<&KeyMaterial>,
    encrypt_to: &[&KeyMaterial],
    entity: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let sign = sign.map(stored);
    let publics: Vec<&[u8]> = encrypt_to.iter().map(|key| key.public.as_slice()).collect();
    crypto().protect(&Protect {
        scheme: CryptoScheme::OpenPgp,
        entity,
        sign: sign.as_ref(),
        encrypt_to: &publics,
        hidden_to: &[],
        inline: true,
    })
}

#[test]
fn an_inline_signature_is_a_cleartext_signed_text_body() {
    let alice = alice();
    let message = protect_inline(Some(&alice), &[], TEXT).unwrap();
    let (head, body) = split(&message);
    assert!(head.starts_with("Content-Type: text/plain"), "{head}");
    assert!(!head.contains("multipart"));
    assert!(
        body.starts_with("-----BEGIN PGP SIGNED MESSAGE-----"),
        "{body}"
    );
    assert!(body.contains("Hello Bob,"));
    // The text is readable, and a dashed line is escaped as the format says.
    assert!(body.contains("\r\n- - a dashed line\r\n"), "{body}");
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(!found.security.encrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let (_, shown) = split(&found.entity.unwrap());
    assert_eq!(shown, "Hello Bob,\r\n- a dashed line\r\nthe end.\r\n");
}

#[test]
fn a_changed_inline_signed_text_is_invalid() {
    let alice = alice();
    let message = protect_inline(Some(&alice), &[], TEXT).unwrap();
    let changed = String::from_utf8(message)
        .unwrap()
        .replace("Hello Bob", "Hello Eve");
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(changed.as_bytes(), Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Invalid);
}

#[test]
fn inline_encryption_is_an_armored_message_every_recipient_opens() {
    let (alice, bob) = (alice(), bob());
    let message = protect_inline(None, &[&bob, &alice], TEXT).unwrap();
    let (head, body) = split(&message);
    assert!(head.starts_with("Content-Type: text/plain"), "{head}");
    assert!(body.starts_with("-----BEGIN PGP MESSAGE-----"), "{body}");
    assert!(!body.contains("Hello Bob"));
    for reader in [&alice, &bob] {
        let found = opened(&message, None, &Ring::new().own(reader));
        assert!(found.security.encrypted && found.security.decrypted);
        assert!(found.security.signature.is_none());
        let (_, shown) = split(&found.entity.unwrap());
        assert_eq!(shown, "Hello Bob,\r\n- a dashed line\r\nthe end.\r\n");
    }
    let found = opened(&message, None, &Ring::new());
    assert!(found.security.encrypted && !found.security.decrypted);
}

#[test]
fn an_inline_message_signed_and_encrypted_is_checked_inside() {
    let (alice, bob) = (alice(), bob());
    let message = protect_inline(Some(&alice), &[&bob], TEXT).unwrap();
    assert!(!String::from_utf8_lossy(&message).contains("Hello Bob"));
    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    // The sender's copy stays readable.
    let ring = Ring::new().own(&alice).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.decrypted);
}

#[test]
fn inline_text_with_other_characters_survives_the_transfer_encoding() {
    let alice = alice();
    let entity = "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nGr\u{fc}\u{df}e aus K\u{f6}ln\r\n";
    let message = protect_inline(Some(&alice), &[], entity.as_bytes()).unwrap();
    assert!(message.is_ascii());
    assert!(String::from_utf8_lossy(&message).contains("quoted-printable"));
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let (_, shown) = split(&found.entity.unwrap());
    assert_eq!(shown, "Gr\u{fc}\u{df}e aus K\u{f6}ln\r\n");
}

#[test]
fn inline_protection_refuses_what_is_not_a_plain_text_body() {
    let alice = alice();
    let html = b"Content-Type: text/html; charset=utf-8\r\n\r\n<p>Hi</p>\r\n";
    let multipart = b"Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nHi\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>Hi</p>\r\n--b--\r\n";
    let latin1 = b"Content-Type: text/plain; charset=iso-8859-1\r\n\r\nHi\r\n";
    for entity in [html.as_slice(), multipart.as_slice(), latin1.as_slice()] {
        for encrypt_to in [&[][..], &[&alice][..]] {
            let error = protect_inline(Some(&alice), encrypt_to, entity).unwrap_err();
            assert!(matches!(error, CryptoError::Unsupported(_)), "{error:?}");
        }
    }
}

fn protect_file(
    sign: Option<&KeyMaterial>,
    encrypt_to: &[&KeyMaterial],
    data: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let sign = sign.map(stored);
    let publics: Vec<&[u8]> = encrypt_to.iter().map(|key| key.public.as_slice()).collect();
    crypto().protect_file(&ProtectFile {
        scheme: CryptoScheme::OpenPgp,
        data,
        sign: sign.as_ref(),
        encrypt_to: &publics,
        hidden_to: &[],
    })
}

/// A message of Bob's with one attachment, `data` base64-encoded.
fn with_attachment(name: &str, data: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    let mut message = format!(
        "Content-Type: multipart/mixed; boundary=m\r\n\r\n\
         --m\r\nContent-Type: text/plain\r\n\r\nsee attached\r\n\
         --m\r\nContent-Type: application/octet-stream; name=\"{name}\"\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n"
    )
    .into_bytes();
    for chunk in encoded.as_bytes().chunks(76) {
        message.extend_from_slice(chunk);
        message.extend_from_slice(b"\r\n");
    }
    message.extend_from_slice(b"--m--\r\n");
    message
}

#[test]
fn an_armored_block_in_an_html_body_is_opened_and_the_part_becomes_text() {
    let (alice, bob) = (alice(), bob());
    let sealed = protect_inline(Some(&alice), &[&bob], TEXT).unwrap();
    let (_, armored) = split(&sealed);
    // A mail program that writes HTML puts a break at every line.
    let page = format!(
        "<html><body><p>Hi</p><pre>{}</pre></body></html>\r\n",
        armored.trim_end().replace("\r\n", "<br>\r\n")
    );
    let message = format!("Content-Type: text/html; charset=utf-8\r\n\r\n{page}");
    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let found = opened(message.as_bytes(), Some("alice@example.com"), &ring);
    assert!(found.security.encrypted && found.security.decrypted);
    // The greeting before the block is not signed.
    assert_eq!(signature_of(&found).status, SignatureStatus::Untrusted);
    let (head, shown) = split(&found.entity.unwrap());
    assert!(head.contains("text/plain"), "{head}");
    assert!(shown.contains("Hello Bob,"), "{shown:?}");
    assert!(shown.contains("- a dashed line"), "{shown:?}");
    assert!(!shown.contains("BEGIN PGP"));
    // Without the key the page stays as it is, and is said to be shut.
    let found = opened(message.as_bytes(), None, &Ring::new());
    assert!(found.security.encrypted && !found.security.decrypted);
}

#[test]
fn a_file_encrypted_one_by_one_is_decrypted_under_its_original_name() {
    use base64::Engine as _;
    let (alice, bob) = (alice(), bob());
    let data = b"\x00\x01PDF contents\xff";
    let sealed = protect_file(Some(&alice), &[&bob], data).unwrap();
    assert!(!sealed.windows(data.len()).any(|window| window == data));
    let message = with_attachment("report.pdf.pgp", &sealed);

    let ring = Ring::new().own(&bob).held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert!(found.security.encrypted && found.security.decrypted);
    let text = String::from_utf8(found.entity.unwrap()).unwrap();
    assert!(text.contains("see attached"), "{text}");
    assert!(!text.contains("report.pdf.pgp"), "{text}");
    assert!(text.contains("filename=\"report.pdf\""), "{text}");
    assert!(text.contains("application/pdf"), "{text}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
    assert!(text.contains(&encoded), "{text}");

    // Not for this reader: the file stays as it came.
    let found = opened(&message, None, &Ring::new().own(&alice));
    assert!(found.security.encrypted);
}

#[test]
fn what_lies_beside_a_file_no_key_opens_stays_readable() {
    let (alice, bob) = (alice(), bob());
    let sealed = protect_file(None, &[&bob], b"contents").unwrap();
    let message = String::from_utf8(with_attachment("report.pdf.pgp", &sealed))
        .unwrap()
        .replace(
            "--m--\r\n",
            "--m\r\nContent-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename=\"invoice.pdf\"\r\n\r\n%PDF\r\n--m--\r\n",
        );
    for ring in [Ring::new(), Ring::new().own(&alice)] {
        let found = opened(message.as_bytes(), None, &ring);
        assert!(found.security.encrypted && !found.security.decrypted);
        let shown = fluxmail_engine::parse::body(
            fluxmail_proto::MessageId::new(1),
            &found.entity.expect("the readable parts"),
        );
        assert_eq!(shown.text.as_deref().map(str::trim), Some("see attached"));
        let names: Vec<_> = shown
            .attachments
            .iter()
            .filter_map(|file| file.name.as_deref())
            .collect();
        assert_eq!(names, ["report.pdf.pgp", "invoice.pdf"]);
    }
}

#[test]
fn text_with_a_quoted_or_damaged_block_stays_readable() {
    let bob = bob();
    let sealed = protect_inline(None, &[&bob], TEXT).unwrap();
    let (_, block) = split(&sealed);
    let quoted: String = block.lines().map(|line| format!("> {line}\r\n")).collect();
    let cut: String = block
        .lines()
        .enumerate()
        .filter(|(index, _)| *index != 3)
        .map(|(_, line)| format!("{line}\r\n"))
        .collect();
    let made_up = "-----BEGIN PGP MESSAGE-----\r\n\r\nAAAA\r\n-----END PGP MESSAGE-----\r\n";
    for block in [quoted.as_str(), cut.as_str(), made_up] {
        let message = text_entity(format!("My answer.\r\n\r\n{block}").as_bytes());
        // Nothing found leaves the message as it came.
        if let Some(found) = open(&message, None, &Ring::new().own(&bob)).unwrap() {
            assert!(!found.security.decrypted, "{block}");
            let (_, shown) = split(&found.entity.expect("the readable text"));
            assert!(shown.contains("My answer."), "{shown}");
        }
    }
}

#[test]
fn a_cleartext_signature_covers_text_in_its_own_charset() {
    use pgp::composed::{ArmorOptions, Deserializable, DetachedSignature};
    let alice = alice();
    let text = b"Gr\xfc\xdfe aus K\xf6ln";
    let signature = protect_file(Some(&alice), &[], text).unwrap();
    let signature = DetachedSignature::from_reader_single(std::io::Cursor::new(signature))
        .unwrap()
        .0
        .to_armored_string(ArmorOptions::default())
        .unwrap();
    let mut message = b"Content-Type: text/plain; charset=iso-8859-1\r\n\
        Content-Transfer-Encoding: 8bit\r\n\r\n\
        -----BEGIN PGP SIGNED MESSAGE-----\r\nHash: SHA512\r\n\r\n"
        .to_vec();
    message.extend_from_slice(text);
    message.extend_from_slice(b"\r\n");
    message.extend_from_slice(signature.as_bytes());
    let ring = Ring::new().held(&public_only(&alice));
    let found = opened(&message, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let shown =
        fluxmail_engine::parse::body(fluxmail_proto::MessageId::new(1), &found.entity.unwrap());
    assert_eq!(
        shown.text.as_deref().map(str::trim),
        Some("Gr\u{fc}\u{df}e aus K\u{f6}ln")
    );
}

#[test]
fn a_signature_by_a_revoked_or_expired_subkey_is_not_trusted() {
    use pgp::composed::{ArmorOptions, KeyType, SecretKeyParamsBuilder, SubkeyParamsBuilder};
    use pgp::packet::{SignatureConfig, SignatureType, Subpacket, SubpacketData};
    use pgp::types::{Duration, KeyDetails, Password, Timestamp};

    let created = Timestamp::from_secs(u32::try_from(NOW).unwrap());
    let subkey = SubkeyParamsBuilder::default()
        .key_type(KeyType::Ed25519Legacy)
        .can_sign(true)
        .created_at(created)
        .build()
        .unwrap();
    // The primary key only certifies: the subkey signs.
    let secret = SecretKeyParamsBuilder::default()
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(false)
        .created_at(created)
        .primary_user_id("Alice Example <alice@example.com>".to_owned())
        .subkey(subkey)
        .build()
        .unwrap()
        .generate(rand::rngs::OsRng)
        .unwrap();
    let armored = secret.to_armored_string(ArmorOptions::default()).unwrap();
    let alice = stored(&import_one(armored.as_bytes(), None));
    let signed_after = |days: i64| {
        crypto_at(NOW + days * 86_400)
            .protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&alice),
                encrypt_to: &[],
                hidden_to: &[],
                inline: false,
            })
            .unwrap()
    };

    let public = secret.to_public_key();
    let subkey = public.public_subkeys.first().unwrap();
    let signer = &secret.primary_key;
    let bind = |config: SignatureConfig| {
        config
            .sign_subkey_binding(signer, signer.public_key(), &Password::empty(), &subkey.key)
            .unwrap()
    };
    let mut revocation =
        SignatureConfig::from_key(rand::rngs::OsRng, signer, SignatureType::SubkeyRevocation)
            .unwrap();
    revocation.hashed_subpackets = vec![
        Subpacket::regular(SubpacketData::SignatureCreationTime(created)).unwrap(),
        Subpacket::regular(SubpacketData::IssuerFingerprint(signer.fingerprint())).unwrap(),
    ];
    let mut dated = subkey
        .signatures
        .first()
        .and_then(pgp::packet::Signature::config)
        .unwrap()
        .clone();
    dated.hashed_subpackets.push(
        Subpacket::regular(SubpacketData::KeyExpirationTime(Duration::from_secs(
            86_400,
        )))
        .unwrap(),
    );
    let (revoked, dated) = (bind(revocation), bind(dated));

    // The subkey ends a day after it was made. Mail signed before that stays
    // valid; a revocation takes it back.
    for (more, signed, read, expected) in [
        (None, 0, 2, SignatureStatus::Valid),
        (Some(&revoked), 0, 0, SignatureStatus::Untrusted),
        (Some(&dated), 0, 0, SignatureStatus::Valid),
        (Some(&dated), 0, 2, SignatureStatus::Valid),
        (Some(&dated), 2, 3, SignatureStatus::Untrusted),
    ] {
        let mut copy = public.clone();
        copy.public_subkeys[0].signatures.extend(more.cloned());
        let copy = copy.to_armored_string(ArmorOptions::default()).unwrap();
        let ring = Ring::new().held(&import_one(copy.as_bytes(), None));
        let found = crypto_at(NOW + read * 86_400)
            .unprotect(&signed_after(signed), Some("alice@example.com"), &ring)
            .unwrap()
            .unwrap();
        assert_eq!(
            signature_of(&found).status,
            expected,
            "{more:?} {signed} {read}"
        );
    }
}

#[test]
fn an_attachment_that_is_no_encrypted_message_is_left_alone() {
    let message = with_attachment("OpenPGP_key.asc", b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n");
    assert!(open(&message, None, &Ring::new()).unwrap().is_none());
}

#[test]
fn a_file_is_encrypted_or_signed_on_its_own_and_never_left_unprotected() {
    let (alice, bob) = (alice(), bob());
    let data = b"plain file bytes, long enough to find";
    let encrypted = protect_file(None, &[&bob], data).unwrap();
    assert!(!encrypted.windows(data.len()).any(|window| window == data));
    let signed = protect_file(Some(&alice), &[], data).unwrap();
    assert!(!signed.is_empty());
    assert!(!signed.windows(data.len()).any(|window| window == data));
    let error = protect_file(None, &[], data).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

// ---------------------------------------------------------------------------
// Hidden recipients
// ---------------------------------------------------------------------------

/// The key ids the armored OpenPGP message in `encrypted` names, in order;
/// all zeros for a recipient it does not name.
fn named_recipients(encrypted: &[u8]) -> Vec<String> {
    let (_, body) = split(encrypted);
    let armored: String = body
        .lines()
        .skip_while(|line| *line != "-----BEGIN PGP MESSAGE-----")
        .take_while(|line| *line != "-----END PGP MESSAGE-----")
        .chain(["-----END PGP MESSAGE-----"])
        .map(|line| format!("{line}\n"))
        .collect();
    let binary = pgp::armor::Dearmor::new(std::io::Cursor::new(armored.as_bytes()));
    pgp::packet::PacketParser::new(std::io::BufReader::new(binary))
        .filter_map(Result::ok)
        .filter_map(|packet| match packet {
            pgp::packet::Packet::PublicKeyEncryptedSessionKey(key) => {
                Some(key.id().unwrap().to_string())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_hidden_recipient_reads_the_message_and_is_not_named_in_it() {
    let (alice, bob) = (alice(), bob());
    let carol = generate("Carol", "carol@example.com");
    let protect = |hidden_to: &[&[u8]]| {
        crypto()
            .protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&stored(&alice)),
                encrypt_to: &[bob.public.as_slice()],
                hidden_to,
                inline: false,
            })
            .unwrap()
    };
    let anonymous = "0".repeat(16);
    let message = protect(&[carol.public.as_slice()]);
    let named = named_recipients(&message);
    assert_eq!(named.len(), 3);
    assert_eq!(named.iter().filter(|id| **id == anonymous).count(), 1);
    for reader in [&alice, &bob, &carol] {
        let ring = Ring::new().own(reader).held(&public_only(&alice));
        let found = opened(&message, Some("alice@example.com"), &ring);
        assert!(found.security.decrypted, "{:?}", reader.addresses);
    }
    // Someone named already is not there a second time.
    let named = named_recipients(&protect(&[bob.public.as_slice()]));
    assert_eq!(named.len(), 2);
    assert!(!named.contains(&anonymous));
}

// ---------------------------------------------------------------------------
// Renewed keys
// ---------------------------------------------------------------------------

#[test]
fn a_renewed_copy_of_a_key_brings_its_new_expiry_and_an_old_one_changes_nothing() {
    let old = generate_as(None, Some(30)).unwrap();
    let new = crypto_at(NOW + 60)
        .set_expiry(&old.public, old.secret.as_deref().unwrap(), Some(365))
        .unwrap();
    let renewed = crypto_at(NOW + 60).renew(&old.public, &new.public).unwrap();
    assert_eq!(renewed.fingerprint, old.fingerprint);
    assert_eq!(renewed.expires, new.expires);
    assert_eq!(renewed.secret, None);
    // Mail can be encrypted to it after the first expiry.
    crypto_at(NOW + 31 * 86_400)
        .protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &inner(),
            sign: None,
            encrypt_to: &[renewed.public.as_slice()],
            hidden_to: &[],
            inline: false,
        })
        .unwrap();
    for copy in [&old, &new] {
        let again = crypto_at(NOW + 60)
            .renew(&renewed.public, &copy.public)
            .unwrap();
        assert_eq!(again.public, renewed.public);
    }
    let error = crypto().renew(&old.public, &bob().public).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn a_copy_from_before_a_revocation_does_not_undo_it() {
    let key = bob();
    let revoked = crypto_at(NOW + 60)
        .revoke(
            &key.public,
            key.secret.as_deref().unwrap(),
            &fluxmail_engine::Revoke {
                reason: fluxmail_proto::KeyRevocationReason::Compromised,
                description: "",
            },
        )
        .unwrap();
    for (held, received) in [(&revoked, &key), (&key, &revoked)] {
        let renewed = crypto_at(NOW + 60)
            .renew(&held.public, &received.public)
            .unwrap();
        assert!(renewed.revoked);
    }
}

#[test]
fn a_copy_of_a_key_does_not_add_an_address_to_it() {
    let full = import_one(&fixture("pgp/multi.pub.asc"), None);
    assert!(full.addresses.len() > 1);
    let address = full.addresses.first().unwrap();
    let held = crypto()
        .discovered_keys(&full.public, address)
        .unwrap()
        .remove(0);
    let renewed = crypto().renew(&held.public, &full.public).unwrap();
    assert_eq!(renewed.addresses, [address.as_str()]);
}

// ---------------------------------------------------------------------------
// Generation options, protected storage and backups
// ---------------------------------------------------------------------------

fn generate_as(
    algorithm: Option<KeyAlgorithm>,
    expires_in_days: Option<u32>,
) -> Result<KeyMaterial, CryptoError> {
    crypto().generate(&Generate {
        scheme: CryptoScheme::OpenPgp,
        name: "Dana Example",
        address: "dana@example.com",
        algorithm,
        expires_in_days,
        version: OpenPgpVersion::V4,
    })
}

#[test]
fn a_key_with_an_expiry_works_until_then() {
    let key = generate_as(None, Some(30)).unwrap();
    let ends = NOW + 30 * 86_400;
    assert_eq!(key.expires, Some(ends));
    let signed = |at: i64| {
        crypto_at(at).protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &inner(),
            sign: Some(&stored(&key)),
            encrypt_to: &[],
            hidden_to: &[],
            inline: false,
        })
    };
    assert!(signed(ends - 60).is_ok());
    let error = signed(ends + 60).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
    // And nobody can encrypt to it afterwards.
    let bob = bob();
    let error = crypto_at(ends + 60)
        .protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &inner(),
            sign: Some(&stored(&bob)),
            encrypt_to: &[key.public.as_slice()],
            hidden_to: &[],
            inline: false,
        })
        .unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

#[test]
fn an_expiry_that_cannot_be_expressed_is_refused() {
    for days in [0, u32::MAX] {
        let error = generate_as(None, Some(days)).unwrap_err();
        assert!(
            matches!(error, CryptoError::Malformed(_)),
            "{days}: {error:?}"
        );
    }
}

const VERSIONS: [OpenPgpVersion; 2] = [OpenPgpVersion::V4, OpenPgpVersion::V6];

fn generate_version(
    version: OpenPgpVersion,
    algorithm: Option<KeyAlgorithm>,
    address: &str,
) -> KeyMaterial {
    crypto()
        .generate(&Generate {
            scheme: CryptoScheme::OpenPgp,
            name: "Dana Example",
            address,
            algorithm,
            expires_in_days: None,
            version,
        })
        .unwrap()
}

/// The version of the SEIPD packet of the armored OpenPGP message in a
/// PGP/MIME entity: 1 is the MDC-protected data every program reads, 2 the
/// AEAD protected data of RFC 9580.
fn seipd_version(encrypted: &[u8]) -> usize {
    let (_, body) = split(encrypted);
    let armored: String = body
        .lines()
        .skip_while(|line| *line != "-----BEGIN PGP MESSAGE-----")
        .take_while(|line| *line != "-----END PGP MESSAGE-----")
        .chain(["-----END PGP MESSAGE-----"])
        .map(|line| format!("{line}\n"))
        .collect();
    let binary = pgp::armor::Dearmor::new(std::io::Cursor::new(armored.as_bytes()));
    pgp::packet::PacketParser::new(std::io::BufReader::new(binary))
        .filter_map(Result::ok)
        .find_map(|packet| match packet {
            pgp::packet::Packet::SymEncryptedProtectedData(data) => Some(data.version()),
            _ => None,
        })
        .expect("an encrypted data packet")
}

#[test]
fn a_version_6_key_is_a_version_6_key() {
    let v4 = generate_version(OpenPgpVersion::V4, None, "dana@example.com");
    let v6 = generate_version(OpenPgpVersion::V6, None, "dana@example.com");
    // A v4 fingerprint is the 20 bytes of SHA-1, a v6 the 32 of SHA-256.
    assert_eq!(v4.fingerprint.len(), 40);
    assert_eq!(v6.fingerprint.len(), 64);
    assert_eq!(v6.addresses, ["dana@example.com"]);
    assert_eq!(v6.expires, None);
    assert!(!v6.revoked);
    // Read back from either part, it is the same key.
    let from_public = import_one(&v6.public, None);
    assert_eq!(from_public.fingerprint, v6.fingerprint);
    let from_secret = import_one(v6.secret.as_deref().unwrap().as_bytes(), None);
    assert_eq!(from_secret.fingerprint, v6.fingerprint);
    assert_eq!(from_secret.public, v6.public);
}

#[test]
fn keys_of_every_version_and_curve_sign_and_receive_each_others_mail() {
    let algorithms = [
        KeyAlgorithm::Curve25519,
        KeyAlgorithm::P256,
        KeyAlgorithm::P384,
        KeyAlgorithm::P521,
    ];
    let bob = bob();
    for version in VERSIONS {
        for algorithm in algorithms {
            let dana = generate_version(version, Some(algorithm), "dana@example.com");
            let label = format!("{version:?} {algorithm:?}");
            // Dana signs to Bob and Bob replies encrypted to Dana.
            let signed = protect(Some(&dana), &[&bob], &inner()).expect(&label);
            let ring = Ring::new().own(&bob).held(&public_only(&dana));
            let found = opened(&signed, Some("dana@example.com"), &ring);
            assert!(found.security.decrypted, "{label}");
            assert_eq!(
                signature_of(&found).status,
                SignatureStatus::Valid,
                "{label}"
            );
            let reply = protect(Some(&bob), &[&dana], &inner()).expect(&label);
            let found = opened(&reply, Some("bob@example.com"), &Ring::new().own(&dana));
            assert!(found.security.decrypted, "{label}");
        }
    }
}

#[test]
fn mail_to_version_6_keys_is_aead_protected_and_other_mail_is_not() {
    let (v6_a, v6_b) = (
        generate_version(OpenPgpVersion::V6, None, "a@example.com"),
        generate_version(OpenPgpVersion::V6, None, "b@example.com"),
    );
    let v4 = bob();
    let to_both_v6 = protect(Some(&v6_a), &[&v6_a, &v6_b], &inner()).unwrap();
    assert_eq!(seipd_version(&to_both_v6), 2);
    // Every recipient opens it, and the signature inside is the sender's.
    for (own, sender) in [(&v6_b, &v6_a), (&v6_a, &v6_a)] {
        let ring = Ring::new().own(own).held(&public_only(sender));
        let found = opened(&to_both_v6, Some("a@example.com"), &ring);
        assert!(found.security.decrypted);
        assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    }
    // One recipient who may not read AEAD makes the message the old kind.
    let mixed = protect(None, &[&v6_a, &v4], &inner()).unwrap();
    assert_eq!(seipd_version(&mixed), 1);
    for own in [&v6_a, &v4] {
        assert!(
            opened(&mixed, None, &Ring::new().own(own))
                .security
                .decrypted
        );
    }
    let to_v4 = protect(None, &[&v4], &inner()).unwrap();
    assert_eq!(seipd_version(&to_v4), 1);
}

#[test]
fn a_version_6_key_with_an_expiry_expires_and_an_s_mime_key_is_not_version_6() {
    let key = generate_as_version(OpenPgpVersion::V6, Some(10));
    assert_eq!(key.expires, Some(NOW + 10 * 86_400));
    assert_eq!(import_one(&key.public, None).expires, key.expires);
    let error = crypto()
        .generate(&Generate {
            scheme: CryptoScheme::Smime,
            name: "Dana",
            address: "dana@example.com",
            algorithm: None,
            expires_in_days: None,
            version: OpenPgpVersion::V6,
        })
        .unwrap_err();
    assert!(matches!(error, CryptoError::Unsupported(_)), "{error:?}");
}

fn generate_as_version(version: OpenPgpVersion, expires_in_days: Option<u32>) -> KeyMaterial {
    crypto()
        .generate(&Generate {
            scheme: CryptoScheme::OpenPgp,
            name: "Dana Example",
            address: "dana@example.com",
            algorithm: None,
            expires_in_days,
            version,
        })
        .unwrap()
}

// ---------------------------------------------------------------------------
// Revocation and expiry of a key of one's own
// ---------------------------------------------------------------------------

fn revoke(key: &KeyMaterial) -> Result<KeyMaterial, CryptoError> {
    crypto().revoke(
        &key.public,
        key.secret.as_deref().unwrap(),
        &Revoke {
            reason: KeyRevocationReason::Compromised,
            description: "the laptop was lost",
        },
    )
}

#[test]
fn a_revoked_key_of_one_s_own_is_refused_for_use_and_hands_out_its_certificate() {
    let bob = bob();
    for version in VERSIONS {
        let key = generate_as_version(version, None);
        assert!(!key.revoked);
        let revoked = revoke(&key).unwrap();
        let label = format!("{version:?}");
        // The key is the same key, now revoked, in both parts.
        assert!(revoked.revoked, "{label}");
        assert_eq!(revoked.fingerprint, key.fingerprint);
        assert_eq!(revoked.addresses, key.addresses);
        assert!(import_one(&revoked.public, None).revoked, "{label}");
        let secret = revoked.secret.as_deref().unwrap();
        assert!(import_one(secret.as_bytes(), None).revoked, "{label}");
        // It signs and receives no more.
        let error = protect(Some(&revoked), &[&bob], &inner()).unwrap_err();
        assert!(
            matches!(error, CryptoError::Unusable(_)),
            "{label}: {error:?}"
        );
        let error = protect(Some(&bob), &[&revoked], &inner()).unwrap_err();
        assert!(
            matches!(error, CryptoError::Unusable(_)),
            "{label}: {error:?}"
        );
        // The key as it was before still does.
        assert!(protect(Some(&key), &[&bob], &inner()).is_ok(), "{label}");
        // The certificate names the key and revokes it, and nothing else.
        let certificate = crypto().revocation_certificate(&revoked.public).unwrap();
        assert!(
            certificate.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"),
            "{label}"
        );
        assert!(!certificate.contains("PRIVATE"), "{label}");
        // Its owner's own copy of the key reads it as the revocation of that
        // key; a bare certificate is not a key that can be imported.
        let (parsed, _) =
            <pgp::composed::SignedPublicKey as pgp::composed::Deserializable>::from_string(
                &certificate,
            )
            .unwrap();
        assert_eq!(
            format!(
                "{:X}",
                pgp::types::KeyDetails::fingerprint(&parsed.primary_key)
            ),
            key.fingerprint,
            "{label}"
        );
        assert_eq!(parsed.details.revocation_signatures.len(), 1, "{label}");
        assert!(parsed.details.users.is_empty(), "{label}");
        assert!(parsed.public_subkeys.is_empty(), "{label}");
    }
}

#[test]
fn revoking_what_cannot_be_revoked_is_refused() {
    let key = alice();
    let revoked = revoke(&key).unwrap();
    // Twice.
    let error = revoke(&revoked).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
    // With the secret part of another key.
    let error = crypto()
        .revoke(
            &key.public,
            bob().secret.as_deref().unwrap(),
            &Revoke {
                reason: KeyRevocationReason::Retired,
                description: "",
            },
        )
        .unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
    // With a secret part that is protected.
    let sealed = crypto()
        .seal(CryptoScheme::OpenPgp, key.secret.as_deref().unwrap(), "pw")
        .unwrap();
    let error = crypto()
        .revoke(
            &key.public,
            &sealed,
            &Revoke {
                reason: KeyRevocationReason::Retired,
                description: "",
            },
        )
        .unwrap_err();
    assert!(
        matches!(error, CryptoError::PassphraseRequired),
        "{error:?}"
    );
    // A key that is not revoked has no certificate.
    let error = crypto().revocation_certificate(&key.public).unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

#[test]
fn a_protected_secret_part_keeps_its_passphrase_and_takes_the_revocation_along() {
    let key = alice();
    let revoked = revoke(&key).unwrap();
    let sealed = crypto()
        .seal(CryptoScheme::OpenPgp, key.secret.as_deref().unwrap(), "pw")
        .unwrap();
    let updated = crypto().update_secret(&sealed, &revoked.public).unwrap();
    // Still protected.
    assert!(matches!(
        crypto().import(updated.as_bytes(), None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().unseal(CryptoScheme::OpenPgp, &updated, "wrong"),
        Err(CryptoError::WrongPassphrase)
    ));
    // Opened, it is the revoked key with its secret material intact.
    let opened_secret = crypto()
        .unseal(CryptoScheme::OpenPgp, &updated, "pw")
        .unwrap();
    let back = import_one(opened_secret.as_bytes(), None);
    assert!(back.revoked);
    assert_eq!(back.fingerprint, key.fingerprint);
    assert_eq!(back.public, revoked.public);
    // The public key of another key is not its.
    let error = crypto().update_secret(&sealed, &bob().public).unwrap_err();
    assert!(matches!(error, CryptoError::Malformed(_)), "{error:?}");
}

#[test]
fn setting_an_expiry_changes_what_the_key_says_for_both_versions() {
    let bob = bob();
    for version in VERSIONS {
        let label = format!("{version:?}");
        let key = generate_as_version(version, None);
        let day = 86_400;
        // Dated 30 days from now.
        let dated = crypto()
            .set_expiry(&key.public, key.secret.as_deref().unwrap(), Some(30))
            .unwrap();
        let ends = NOW + 30 * day;
        assert_eq!(dated.expires, Some(ends), "{label}");
        assert_eq!(dated.fingerprint, key.fingerprint, "{label}");
        assert_eq!(
            import_one(&dated.public, None).expires,
            Some(ends),
            "{label}"
        );
        let secret = dated.secret.as_deref().unwrap();
        assert_eq!(
            import_one(secret.as_bytes(), None).expires,
            Some(ends),
            "{label}"
        );
        // It works until then, and not after.
        let at = |now: i64, key: &KeyMaterial| {
            crypto_at(now).protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&stored(key)),
                encrypt_to: &[],
                hidden_to: &[],
                inline: false,
            })
        };
        assert!(at(ends - 60, &dated).is_ok(), "{label}");
        let error = at(ends + 60, &dated).unwrap_err();
        assert!(
            matches!(error, CryptoError::Unusable(_)),
            "{label}: {error:?}"
        );
        let error = protect(Some(&bob), &[&dated], &inner());
        assert!(error.is_ok(), "{label}");
        let error = crypto_at(ends + 60)
            .protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&stored(&bob)),
                encrypt_to: &[dated.public.as_slice()],
                hidden_to: &[],
                inline: false,
            })
            .unwrap_err();
        assert!(
            matches!(error, CryptoError::Unusable(_)),
            "{label}: {error:?}"
        );
        // After it ended, the key is dated again: 10 days from then.
        let later = ends + 60;
        let renewed = crypto_at(later)
            .set_expiry(&dated.public, secret, Some(10))
            .unwrap();
        assert_eq!(renewed.expires, Some(later + 10 * day), "{label}");
        assert!(at(later + day, &renewed).is_ok(), "{label}");
        let error = crypto_at(later + 11 * day)
            .protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&stored(&bob)),
                encrypt_to: &[renewed.public.as_slice()],
                hidden_to: &[],
                inline: false,
            })
            .unwrap_err();
        assert!(
            matches!(error, CryptoError::Unusable(_)),
            "{label}: {error:?}"
        );
        // And never.
        let endless = crypto_at(later)
            .set_expiry(&renewed.public, renewed.secret.as_deref().unwrap(), None)
            .unwrap();
        assert_eq!(endless.expires, None, "{label}");
        assert_eq!(import_one(&endless.public, None).expires, None, "{label}");
        assert!(at(later + 3_650 * day, &endless).is_ok(), "{label}");
        // A subkey that encrypts stays usable with the key.
        let reply = crypto_at(later + 3_650 * day)
            .protect(&Protect {
                scheme: CryptoScheme::OpenPgp,
                entity: &inner(),
                sign: Some(&stored(&bob)),
                encrypt_to: &[endless.public.as_slice()],
                hidden_to: &[],
                inline: false,
            })
            .unwrap();
        let found = crypto_at(later + 3_650 * day)
            .unprotect(&reply, None, &Ring::new().own(&endless))
            .unwrap()
            .expect("a protected message");
        assert!(found.security.decrypted, "{label}");
    }
}

#[test]
fn an_expiry_that_cannot_be_set_is_refused() {
    let key = alice();
    let secret = key.secret.as_deref().unwrap();
    for days in [0, u32::MAX] {
        let error = crypto()
            .set_expiry(&key.public, secret, Some(days))
            .unwrap_err();
        assert!(
            matches!(error, CryptoError::Malformed(_)),
            "{days}: {error:?}"
        );
    }
    let revoked = revoke(&key).unwrap();
    let error = crypto()
        .set_expiry(
            &revoked.public,
            revoked.secret.as_deref().unwrap(),
            Some(30),
        )
        .unwrap_err();
    assert!(matches!(error, CryptoError::Unusable(_)), "{error:?}");
}

#[test]
fn a_generated_rsa_key_signs_and_receives() {
    let rsa = generate_as(Some(KeyAlgorithm::Rsa3072), None).unwrap();
    let bob = bob();
    let signed = protect(Some(&rsa), &[&bob], &inner()).unwrap();
    let ring = Ring::new().own(&bob).held(&public_only(&rsa));
    let found = opened(&signed, Some("dana@example.com"), &ring);
    assert!(found.security.decrypted);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
    let reply = protect(Some(&bob), &[&rsa], &inner()).unwrap();
    let found = opened(&reply, None, &Ring::new().own(&rsa));
    assert!(found.security.decrypted);
}

#[test]
fn a_sealed_key_opens_only_with_its_passphrase_and_then_works() {
    let key = alice();
    let secret = key.secret.as_deref().unwrap();
    let sealed = crypto()
        .seal(CryptoScheme::OpenPgp, secret, "correct horse")
        .unwrap();
    assert_ne!(sealed, secret);
    // Sealed, the secret part is a passphrase-protected key.
    assert!(matches!(
        crypto().import(sealed.as_bytes(), None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().unseal(CryptoScheme::OpenPgp, &sealed, "wrong"),
        Err(CryptoError::WrongPassphrase)
    ));
    let opened_secret = crypto()
        .unseal(CryptoScheme::OpenPgp, &sealed, "correct horse")
        .unwrap();
    let unsealed = StoredKey {
        public: key.public.clone(),
        secret: Some(opened_secret),
    };
    let signed = crypto()
        .protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &inner(),
            sign: Some(&unsealed),
            encrypt_to: &[],
            hidden_to: &[],
            inline: false,
        })
        .unwrap();
    let ring = Ring::new().held(&public_only(&key));
    let found = opened(&signed, Some("alice@example.com"), &ring);
    assert_eq!(signature_of(&found).status, SignatureStatus::Valid);
}

#[test]
fn a_secret_key_backup_is_an_armored_key_that_imports_under_the_backup_passphrase() {
    let key = alice();
    let export = crypto()
        .export_secret(
            CryptoScheme::OpenPgp,
            &key.public,
            key.secret.as_deref().unwrap(),
            "backup phrase",
        )
        .unwrap();
    assert_eq!(export.format, SecretKeyFormat::OpenPgpArmor);
    let text = String::from_utf8(export.data.clone()).unwrap();
    assert!(text.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK-----"));
    assert!(matches!(
        crypto().import(&export.data, None),
        Err(CryptoError::PassphraseRequired)
    ));
    assert!(matches!(
        crypto().import(&export.data, Some("other")),
        Err(CryptoError::WrongPassphrase)
    ));
    let back = import_one(&export.data, Some("backup phrase"));
    assert_eq!(back.fingerprint, key.fingerprint);
    assert!(back.secret.is_some());
}
