//! Autocrypt Setup Message payload (Autocrypt Level 1, section 4): the
//! account's secret key, armored with an `Autocrypt-Prefer-Encrypt` header,
//! symmetrically encrypted under the 36-digit Setup Code.

use std::io::Cursor;

use fluxmail_engine::{AutocryptSetupKey, CryptoError};
use pgp::armor::Headers;
use pgp::composed::{
    ArmorOptions, Deserializable, Message, MessageBuilder, SignedSecretKey, TheRing,
};
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::types::{Password, StringToKey};

use super::keys::{armor_options, malformed, parse_secret};
use super::unprotect::read_bounded;

/// A secret key is kilobytes; a larger payload is not one.
const MAX_SETUP_PAYLOAD: u64 = 4 * 1024 * 1024;

/// The header that tells the receiving device the sender's preference.
const PREFER_ENCRYPT: &str = "Autocrypt-Prefer-Encrypt";
/// Iterated and salted S2K count byte (about 16 million octets hashed).
const S2K_COUNT: u8 = 224;
const CODE_DIGITS: usize = 36;

/// The passphrase a Setup Code stands for: its 36 digits in nine blocks of
/// four joined by dashes, however the person wrote them (spaces, dashes or
/// none).
pub(crate) fn passphrase(setup_code: &str) -> Result<String, CryptoError> {
    let digits: Vec<char> = setup_code
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .collect();
    if digits.len() != CODE_DIGITS || !digits.iter().all(char::is_ascii_digit) {
        return Err(CryptoError::Malformed(
            "the Setup Code is 36 digits, in nine blocks of four".into(),
        ));
    }
    Ok(digits
        .chunks(4)
        .map(|block| block.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-"))
}

/// The Setup Message's OpenPGP message for `secret` (armored, unprotected):
/// the armored key (with `Autocrypt-Prefer-Encrypt: mutual` when
/// `prefer_encrypt`) in a message encrypted with AES-128 under a key made
/// from the code by an iterated and salted SHA-256 S2K. Its armor says
/// `Passphrase-Format: numeric9x4` and the first two digits of the code in
/// `Passphrase-Begin`.
pub(crate) fn seal(
    secret: &str,
    prefer_encrypt: bool,
    setup_code: &str,
) -> Result<String, CryptoError> {
    let passphrase = passphrase(setup_code)?;
    let key = parse_secret(secret)?;
    let mut inner = Headers::new();
    if prefer_encrypt {
        inner.insert(PREFER_ENCRYPT.to_owned(), vec!["mutual".to_owned()]);
    }
    let armored = key
        .to_armored_string(ArmorOptions {
            headers: (!inner.is_empty()).then_some(&inner),
            include_checksum: true,
        })
        .map_err(malformed)?;

    let mut rng = rand::rngs::OsRng;
    let mut builder = MessageBuilder::from_bytes("", armored.into_bytes())
        .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES128);
    builder
        .encrypt_with_password(
            StringToKey::new_iterated(&mut rng, HashAlgorithm::Sha256, S2K_COUNT),
            &Password::from(passphrase.as_str()),
        )
        .map_err(|error| CryptoError::Failed(error.to_string()))?;
    let mut outer = Headers::new();
    outer.insert(
        "Passphrase-Format".to_owned(),
        vec!["numeric9x4".to_owned()],
    );
    outer.insert(
        "Passphrase-Begin".to_owned(),
        vec![passphrase.chars().take(2).collect()],
    );
    builder
        .to_armored_string(
            rng,
            ArmorOptions {
                headers: Some(&outer),
                include_checksum: true,
            },
        )
        .map_err(|error| CryptoError::Failed(error.to_string()))
}

/// Opens what [`seal`] made. A code that does not open it is
/// [`CryptoError::WrongPassphrase`]; text that is not an OpenPGP message, or
/// a payload that is not a secret key, is [`CryptoError::Malformed`].
pub(crate) fn open(message: &str, setup_code: &str) -> Result<AutocryptSetupKey, CryptoError> {
    let passphrase = passphrase(setup_code)?;
    let (message, headers) =
        Message::from_armor(Cursor::new(message.trim().as_bytes())).map_err(malformed)?;
    if !message.is_encrypted() {
        return Err(CryptoError::Malformed(
            "the Setup Message is not encrypted".into(),
        ));
    }
    // The armor tells the first digits of the code: a mismatch is a wrong
    // code without hashing the passphrase millions of times.
    if let Some(begin) = header(&headers, "Passphrase-Begin")
        && begin.trim().len() >= 2
        && !passphrase.starts_with(begin.trim())
    {
        return Err(CryptoError::WrongPassphrase);
    }
    let password = Password::from(passphrase.as_str());
    let ring = TheRing {
        message_password: vec![&password],
        ..Default::default()
    };
    let mut message = message
        .decrypt_the_ring(ring, true)
        .map(|(message, _)| message)
        .map_err(|_| CryptoError::WrongPassphrase)?;
    for _ in 0..2 {
        if message.is_compressed() {
            message = message.decompress().map_err(malformed)?;
        }
    }
    let plain = read_bounded(&mut message, &mut { MAX_SETUP_PAYLOAD })
        .ok_or(CryptoError::WrongPassphrase)?;
    let (key, inner) = SignedSecretKey::from_armor_single(Cursor::new(plain)).map_err(malformed)?;
    let prefer_encrypt = header(&inner, PREFER_ENCRYPT)
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("mutual"));
    let secret = key.to_armored_string(armor_options()).map_err(malformed)?;
    Ok(AutocryptSetupKey {
        secret,
        prefer_encrypt,
    })
}

/// The first value of an armor header, whatever the case of its name.
fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, values)| values.first())
        .map(String::as_str)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::Generate;
    use fluxmail_proto::{CryptoScheme, OpenPgpVersion};
    use pgp::types::CompressionAlgorithm;

    use super::*;
    use crate::pgp::keys::{generate, import};

    const CODE: &str = "1742-0185-6197-1303-7016-8412-3581-4441-0597";

    fn key() -> String {
        generate(
            &Generate {
                scheme: CryptoScheme::OpenPgp,
                name: "Ada",
                address: "ada@example.com",
                algorithm: None,
                expires_in_days: None,
                version: OpenPgpVersion::V4,
            },
            1_700_000_000,
        )
        .unwrap()
        .secret
        .unwrap()
    }

    #[test]
    fn a_setup_message_that_expands_past_any_key_is_not_read() {
        // A good key followed by more than any key is long.
        let mut payload = key().into_bytes();
        payload.resize(payload.len() + 5 * 1024 * 1024, b'\n');
        let mut rng = rand::rngs::OsRng;
        let mut builder = MessageBuilder::from_bytes("", payload);
        builder.compression(CompressionAlgorithm::ZLIB);
        let mut builder = builder.seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES128);
        builder
            .encrypt_with_password(
                StringToKey::new_iterated(&mut rng, HashAlgorithm::Sha256, S2K_COUNT),
                &Password::from(CODE),
            )
            .unwrap();
        let message = builder
            .to_armored_string(rng, ArmorOptions::default())
            .unwrap();
        assert!(matches!(
            open(&message, CODE),
            Err(CryptoError::WrongPassphrase)
        ));
    }

    #[test]
    fn a_code_is_normalized_to_nine_blocks() {
        let expected = passphrase(CODE).unwrap();
        assert_eq!(expected, CODE);
        assert_eq!(passphrase(&CODE.replace('-', "")).unwrap(), CODE);
        assert_eq!(passphrase(&CODE.replace('-', " ")).unwrap(), CODE);
        let short = CODE.strip_suffix('7').unwrap();
        for bad in [
            "",
            "1234",
            short,
            &format!("{CODE}1"),
            &CODE.replace('7', "x"),
        ] {
            assert!(
                matches!(passphrase(bad), Err(CryptoError::Malformed(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_message_carries_the_standards_armor_headers() {
        let message = seal(&key(), true, CODE).unwrap();
        assert!(
            message.starts_with("-----BEGIN PGP MESSAGE-----"),
            "{message}"
        );
        assert!(
            message.contains("Passphrase-Format: numeric9x4"),
            "{message}"
        );
        assert!(message.contains("Passphrase-Begin: 17"), "{message}");
        // The key is not readable in it.
        assert!(!message.contains("PRIVATE KEY"));
    }

    #[test]
    fn the_key_and_its_preference_round_trip() {
        let secret = key();
        for prefer in [true, false] {
            let message = seal(&secret, prefer, CODE).unwrap();
            let opened = open(&message, &CODE.replace('-', " ")).unwrap();
            assert_eq!(opened.prefer_encrypt, prefer);
            let again = import(opened.secret.as_bytes(), None).unwrap();
            let original = import(secret.as_bytes(), None).unwrap();
            assert_eq!(again[0].fingerprint, original[0].fingerprint);
            assert!(again[0].secret.is_some());
        }
    }

    #[test]
    fn a_wrong_code_does_not_open_the_message() {
        let message = seal(&key(), true, CODE).unwrap();
        // Same first two digits, so only the encryption can tell.
        let wrong = "1799-0185-6197-1303-7016-8412-3581-4441-0597";
        assert!(matches!(
            open(&message, wrong),
            Err(CryptoError::WrongPassphrase)
        ));
        // A different start is told from the armor.
        let other = "9942-0185-6197-1303-7016-8412-3581-4441-0597";
        assert!(matches!(
            open(&message, other),
            Err(CryptoError::WrongPassphrase)
        ));
        assert!(matches!(
            open(&message, "12"),
            Err(CryptoError::Malformed(_))
        ));
    }

    #[test]
    fn something_else_is_not_a_setup_message() {
        assert!(matches!(
            open("hello", CODE),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            seal("not a key", false, CODE),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            seal(&key(), false, "12"),
            Err(CryptoError::Malformed(_))
        ));
    }
}
