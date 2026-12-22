//! A scripted OpenPGP adapter for tests of Autocrypt: a key is its address,
//! a Setup Message holds its secret key in plain text, and what the engine
//! hands to `protect` is kept for the test to read. Clones share state.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fluxmail_proto::{CryptoScheme, MessageSecurity};

use super::engine::{
    Authority, AutocryptHeader, AutocryptSetupKey, CertificateUsage, Crypto, CryptoError, Generate,
    KeyLookup, KeyMaterial, Protect, ProtectFile, Revocation, Revoke, SecretExport, Unprotected,
};
use super::unused::UnusedService;

const SECRET: &str = "secret-key:";

#[derive(Clone, Default)]
pub(crate) struct ScriptedPgp(Arc<Mutex<Script>>);

#[derive(Default)]
struct Script {
    protected: Vec<Vec<u8>>,
    files: Vec<Vec<u8>>,
    opened: Option<Vec<u8>>,
}

fn script(pgp: &ScriptedPgp) -> MutexGuard<'_, Script> {
    pgp.0.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScriptedPgp {
    /// The inner entities `protect` was given, oldest first.
    pub(crate) fn protected(&self) -> Vec<Vec<u8>> {
        script(self).protected.clone()
    }

    /// The files `protect_file` was given, oldest first.
    pub(crate) fn protected_files(&self) -> Vec<Vec<u8>> {
        script(self).files.clone()
    }

    /// From now on `unprotect` finds every message encrypted and opens it to
    /// `entity`.
    pub(crate) fn opens_as(&self, entity: &[u8]) {
        script(self).opened = Some(entity.to_vec());
    }
}

/// The key whose public part is `public`: an address, with `+until:SECONDS`
/// after it when the key expires. Its fingerprint is the address in capitals.
fn key(public: &str, secret: bool) -> KeyMaterial {
    let (address, expires) = match public.split_once("+until:") {
        Some((address, at)) => (address, at.parse().ok()),
        None => (public, None),
    };
    KeyMaterial {
        scheme: CryptoScheme::OpenPgp,
        fingerprint: address.to_ascii_uppercase(),
        addresses: vec![address.to_owned()],
        names: Vec::new(),
        created: 1,
        expires,
        revoked: false,
        public: public.as_bytes().to_vec(),
        secret: secret.then(|| format!("{SECRET}{address}")),
    }
}

/// The 36 digits of a Setup Code, however grouped.
fn digits(code: &str) -> Result<String, CryptoError> {
    let digits: String = code.chars().filter(|ch| !matches!(ch, '-' | ' ')).collect();
    if digits.len() == 36 && digits.chars().all(|ch| ch.is_ascii_digit()) {
        Ok(digits)
    } else {
        Err(CryptoError::Malformed("the Setup Code is 36 digits".into()))
    }
}

impl Crypto for ScriptedPgp {
    fn import(
        &self,
        data: &[u8],
        passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        let mut text = String::from_utf8_lossy(data).into_owned();
        if text.starts_with("sealed:") {
            let passphrase = passphrase.ok_or(CryptoError::PassphraseRequired)?;
            text = self.unseal(CryptoScheme::OpenPgp, &text, passphrase)?;
        }
        Ok(vec![match text.strip_prefix(SECRET) {
            Some(address) => key(address, true),
            None => key(&text, false),
        }])
    }

    fn generate(&self, request: &Generate<'_>) -> Result<KeyMaterial, CryptoError> {
        Ok(key(request.address, true))
    }

    fn seal(
        &self,
        _scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError> {
        Ok(format!("sealed:{passphrase}:{secret}"))
    }

    fn unseal(
        &self,
        _scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError> {
        secret
            .strip_prefix("sealed:")
            .and_then(|rest| rest.strip_prefix(passphrase))
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::to_owned)
            .ok_or(CryptoError::WrongPassphrase)
    }

    fn export_secret(
        &self,
        scheme: CryptoScheme,
        public: &[u8],
        secret: &str,
        passphrase: &str,
    ) -> Result<SecretExport, CryptoError> {
        UnusedService.export_secret(scheme, public, secret, passphrase)
    }

    fn certificate_request(
        &self,
        name: &str,
        address: &str,
        secret: &str,
    ) -> Result<String, CryptoError> {
        UnusedService.certificate_request(name, address, secret)
    }

    fn certificate_binding(&self, public: &[u8]) -> Result<Option<String>, CryptoError> {
        UnusedService.certificate_binding(public)
    }

    fn certificate_usage(&self, _public: &[u8]) -> Result<CertificateUsage, CryptoError> {
        Ok(CertificateUsage {
            sign: true,
            encrypt: true,
        })
    }

    /// No authority vouches for any certificate here.
    fn certificate_trusted(
        &self,
        _public: &[u8],
        _address: &str,
        _keys: &dyn KeyLookup,
    ) -> Result<bool, CryptoError> {
        Ok(false)
    }

    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        script(self).protected.push(request.entity.to_vec());
        if request.inline {
            return Ok(b"Content-Type: text/plain\r\n\r\nsealed text\r\n".to_vec());
        }
        Ok(b"Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=crypto\r\n\r\nopaque\r\n".to_vec())
    }

    /// Keeps the file as it is, and answers with `sealed:` and its bytes.
    fn protect_file(&self, request: &ProtectFile<'_>) -> Result<Vec<u8>, CryptoError> {
        script(self).files.push(request.data.to_vec());
        let mut sealed = b"sealed:".to_vec();
        sealed.extend_from_slice(request.data);
        Ok(sealed)
    }

    fn unprotect(
        &self,
        _entity: &[u8],
        _sender: Option<&str>,
        _keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        Ok(script(self).opened.clone().map(|entity| Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: true,
                decrypted: true,
                signature: None,
            },
            entity: Some(entity),
            learned: None,
        }))
    }

    /// `addr=ADDRESS; prefer-encrypt=mutual; keydata=PUBLIC`, the public key
    /// as text.
    fn autocrypt_header(
        &self,
        address: &str,
        public: &[u8],
        prefer_encrypt: bool,
    ) -> Result<String, CryptoError> {
        let mutual = if prefer_encrypt {
            " prefer-encrypt=mutual;"
        } else {
            ""
        };
        Ok(format!(
            "addr={address};{mutual} keydata={}",
            String::from_utf8_lossy(public)
        ))
    }

    fn autocrypt_parse(&self, header: &str) -> Result<AutocryptHeader, CryptoError> {
        let mut address = None;
        let mut keydata = None;
        let mut prefer_encrypt = false;
        for attribute in header.split(';') {
            match attribute.trim().split_once('=') {
                Some(("addr", value)) => address = Some(value.trim().to_lowercase()),
                Some(("keydata", value)) => keydata = Some(value.trim().to_owned()),
                Some(("prefer-encrypt", value)) => prefer_encrypt = value.trim() == "mutual",
                _ => {}
            }
        }
        let (Some(address), Some(keydata)) = (address, keydata) else {
            return Err(CryptoError::Malformed("no addr or keydata".into()));
        };
        let mut key = key(&keydata, false);
        key.addresses = vec![address.clone()];
        Ok(AutocryptHeader {
            address,
            prefer_encrypt,
            key,
        })
    }

    fn autocrypt_setup_seal(
        &self,
        secret: &str,
        prefer_encrypt: bool,
        setup_code: &str,
    ) -> Result<String, CryptoError> {
        let code = digits(setup_code)?;
        Ok(format!(
            "-----BEGIN PGP MESSAGE-----\r\nPassphrase-Format: numeric9x4\r\n\r\n{prefer_encrypt}:{code}:{secret}\r\n-----END PGP MESSAGE-----"
        ))
    }

    fn autocrypt_setup_open(
        &self,
        message: &str,
        setup_code: &str,
    ) -> Result<AutocryptSetupKey, CryptoError> {
        let code = digits(setup_code)?;
        let payload = message
            .split_once("\r\n\r\n")
            .and_then(|(_, body)| body.lines().next())
            .ok_or_else(|| CryptoError::Malformed("not a Setup Message".into()))?;
        let mut parts = payload.splitn(3, ':');
        let (Some(prefer), Some(sealed), Some(secret)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(CryptoError::Malformed("not a Setup Message".into()));
        };
        if sealed != code {
            return Err(CryptoError::WrongPassphrase);
        }
        Ok(AutocryptSetupKey {
            secret: secret.to_owned(),
            prefer_encrypt: prefer == "true",
        })
    }

    fn export(&self, scheme: CryptoScheme, public: &[u8]) -> Result<String, CryptoError> {
        UnusedService.export(scheme, public)
    }

    fn discovered_keys(&self, data: &[u8], address: &str) -> Result<Vec<KeyMaterial>, CryptoError> {
        UnusedService.discovered_keys(data, address)
    }

    fn authorities(&self, data: &[u8]) -> Result<Vec<Authority>, CryptoError> {
        UnusedService.authorities(data)
    }

    fn certificate_revocation(
        &self,
        public: &[u8],
        keys: &dyn KeyLookup,
    ) -> Result<Revocation, CryptoError> {
        UnusedService.certificate_revocation(public, keys)
    }

    fn revoke(
        &self,
        public: &[u8],
        secret: &str,
        revocation: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError> {
        UnusedService.revoke(public, secret, revocation)
    }

    fn set_expiry(
        &self,
        public: &[u8],
        secret: &str,
        expires_in_days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError> {
        UnusedService.set_expiry(public, secret, expires_in_days)
    }

    fn update_secret(&self, secret: &str, public: &[u8]) -> Result<String, CryptoError> {
        UnusedService.update_secret(secret, public)
    }

    /// The copy that lasts longer.
    fn renew(&self, held: &[u8], received: &[u8]) -> Result<KeyMaterial, CryptoError> {
        let [held, received] =
            [held, received].map(|public| key(&String::from_utf8_lossy(public), false));
        let ends = |key: &KeyMaterial| key.expires.unwrap_or(i64::MAX);
        Ok(if ends(&received) > ends(&held) {
            received
        } else {
            held
        })
    }

    fn revocation_certificate(&self, public: &[u8]) -> Result<String, CryptoError> {
        UnusedService.revocation_certificate(public)
    }
}
