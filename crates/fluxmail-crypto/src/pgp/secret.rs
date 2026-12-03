//! A secret key at rest and in a backup: every secret component protected by
//! a passphrase (RFC 9580 section 3.7, iterated and salted S2K).

use std::io::Cursor;

use fluxmail_engine::{CryptoError, SecretExport};
use fluxmail_proto::SecretKeyFormat;
use pgp::composed::{Deserializable, SignedSecretKey};
use pgp::types::Password;

use super::keys::{armor_options, malformed, parse_secret, unlock};

/// `secret` (armored, unprotected) with every component locked by
/// `passphrase`.
pub(crate) fn seal(secret: &str, passphrase: &str) -> Result<String, CryptoError> {
    let mut key = parse_secret(secret)?;
    let password = Password::from(passphrase);
    key.primary_key
        .set_password(rand::rngs::OsRng, &password)
        .map_err(malformed)?;
    for subkey in &mut key.secret_subkeys {
        subkey
            .key
            .set_password(rand::rngs::OsRng, &password)
            .map_err(malformed)?;
    }
    key.to_armored_string(armor_options()).map_err(malformed)
}

/// What [`seal`] made, unprotected again; a wrong passphrase is
/// [`CryptoError::WrongPassphrase`].
pub(crate) fn unseal(secret: &str, passphrase: &str) -> Result<String, CryptoError> {
    let (key, _) =
        SignedSecretKey::from_reader_single(Cursor::new(secret.as_bytes())).map_err(malformed)?;
    unlock(key, Some(passphrase))?
        .to_armored_string(armor_options())
        .map_err(malformed)
}

/// A backup of `secret` (armored, unprotected): the armored secret key,
/// locked by `passphrase`.
pub(crate) fn export(secret: &str, passphrase: &str) -> Result<SecretExport, CryptoError> {
    Ok(SecretExport {
        format: SecretKeyFormat::OpenPgpArmor,
        data: seal(secret, passphrase)?.into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::Generate;
    use fluxmail_proto::{CryptoScheme, OpenPgpVersion};

    use super::*;
    use crate::pgp::keys::{generate, import};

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
    fn a_sealed_key_opens_only_with_its_passphrase() {
        let secret = key();
        let sealed = seal(&secret, "correct horse").unwrap();
        assert_ne!(sealed, secret);

        let Err(error) = import(sealed.as_bytes(), None) else {
            panic!("a locked key imported without its passphrase")
        };
        assert!(matches!(error, CryptoError::PassphraseRequired), "{error}");
        assert!(matches!(
            unseal(&sealed, "battery staple"),
            Err(CryptoError::WrongPassphrase)
        ));

        let opened = unseal(&sealed, "correct horse").unwrap();
        let again = import(opened.as_bytes(), None).unwrap();
        let original = import(secret.as_bytes(), None).unwrap();
        assert_eq!(again[0].fingerprint, original[0].fingerprint);
        // Sealing again from the opened key works too.
        seal(&opened, "another").unwrap();
    }

    #[test]
    fn an_export_is_the_armored_key_under_the_passphrase() {
        let secret = key();
        let backup = export(&secret, "backup phrase").unwrap();
        assert_eq!(backup.format, SecretKeyFormat::OpenPgpArmor);
        let text = String::from_utf8(backup.data).unwrap();
        assert!(text.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK-----"));

        let restored = import(text.as_bytes(), Some("backup phrase")).unwrap();
        let original = import(secret.as_bytes(), None).unwrap();
        assert_eq!(restored[0].fingerprint, original[0].fingerprint);
        assert_eq!(restored[0].addresses, ["ada@example.com"]);
        assert!(matches!(
            import(text.as_bytes(), Some("wrong")),
            Err(CryptoError::WrongPassphrase)
        ));
    }

    #[test]
    fn a_secret_that_is_not_a_key_is_refused() {
        assert!(matches!(
            seal("not a key", "pw"),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            unseal("not a key", "pw"),
            Err(CryptoError::Malformed(_))
        ));
    }
}
