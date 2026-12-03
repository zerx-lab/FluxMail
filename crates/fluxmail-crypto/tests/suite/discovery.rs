//! OpenPGP keys a Web Key Directory or a keyserver served for an address:
//! which of them the engine may offer.

use fluxmail_engine::{Crypto, CryptoError, KeyMaterial};

use crate::ring::{crypto, crypto_at, fixture, fixture_text};

fn discovered(file: &str, address: &str) -> Result<Vec<KeyMaterial>, CryptoError> {
    crypto().discovered_keys(&fixture(file), address)
}

fn fingerprints(keys: &[KeyMaterial]) -> Vec<&str> {
    keys.iter().map(|key| key.fingerprint.as_str()).collect()
}

#[test]
fn a_key_naming_the_address_is_found_armored_or_binary() {
    let alice = fixture_text("pgp/alice.fpr");
    for file in ["pgp/alice.pub.asc", "pgp/alice.pub.gpg"] {
        let keys = discovered(file, "alice@example.com").unwrap();
        assert_eq!(fingerprints(&keys), [alice.trim()], "{file}");
        let key = keys.first().unwrap();
        assert_eq!(key.addresses, ["alice@example.com"]);
        assert_eq!(key.names, ["Alice Example <alice@example.com>"]);
        assert_eq!(key.secret, None);
    }
}

#[test]
fn the_address_is_compared_without_regard_to_case() {
    assert_eq!(
        discovered("pgp/alice.pub.asc", " Alice@Example.COM ")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_key_for_another_address_is_not_offered() {
    assert!(
        discovered("pgp/alice.pub.asc", "bob@example.com")
            .unwrap()
            .is_empty()
    );
    assert!(
        discovered("pgp/alice.pub.asc", "alice@example.org")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn only_the_user_ids_naming_the_address_are_kept() {
    let multi = fixture_text("pgp/multi.fpr");
    let keys = discovered("pgp/multi.pub.asc", "multi@example.com").unwrap();
    assert_eq!(fingerprints(&keys), [multi.trim()]);
    let key = keys.first().unwrap();
    assert_eq!(key.addresses, ["multi@example.com"]);
    assert_eq!(key.names, ["Multi Example <multi@example.com>"]);
    // What the engine stores carries no other address either.
    let stored = crypto().import(&key.public, None).unwrap();
    assert_eq!(stored.first().unwrap().addresses, ["multi@example.com"]);
    assert_eq!(stored.first().unwrap().fingerprint, key.fingerprint);

    let other = discovered("pgp/multi.pub.asc", "other@elsewhere.test").unwrap();
    assert_eq!(other.first().unwrap().addresses, ["other@elsewhere.test"]);
    assert_eq!(
        other.first().unwrap().names,
        ["Multi <Other@Elsewhere.Test>"]
    );
}

#[test]
fn a_keyring_gives_the_keys_that_name_the_address() {
    let carol = fixture_text("pgp/carol.fpr");
    let keys = discovered("pgp/ring.pub.asc", "carol@example.com").unwrap();
    assert_eq!(fingerprints(&keys), [carol.trim()]);
    assert!(
        discovered("pgp/ring.pub.asc", "nobody@example.com")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_expired_key_is_not_offered_until_its_time() {
    let file = fixture("pgp/expired.pub.asc");
    assert!(
        crypto()
            .discovered_keys(&file, "expired@example.com")
            .unwrap()
            .is_empty()
    );
    // Ten days into its thirty.
    let then = 1_577_836_800 + 10 * 86_400;
    assert_eq!(
        crypto_at(then)
            .discovered_keys(&file, "expired@example.com")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_revoked_key_is_not_offered() {
    assert!(
        discovered("pgp/revoked.pub.asc", "revoked@example.com")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_key_that_cannot_encrypt_is_not_offered() {
    assert!(
        discovered("pgp/signonly.pub.asc", "signer@example.com")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn secret_keys_and_garbage_are_not_keys_to_discover() {
    for data in [
        fixture("pgp/alice.sec.asc"),
        b"<html>404 not found</html>".to_vec(),
        Vec::new(),
    ] {
        assert!(matches!(
            crypto().discovered_keys(&data, "alice@example.com"),
            Err(CryptoError::Malformed(_))
        ));
    }
}
