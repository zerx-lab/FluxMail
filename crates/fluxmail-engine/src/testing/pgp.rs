//! A scripted OpenPGP adapter for tests of Autocrypt: a key is its address,
//! a Setup Message holds its secret key in plain text, and what the engine
//! hands to `protect` is kept for the test to read. Clones share state.

use std::sync::mpsc::{Receiver, Sender, channel};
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
    opened: Option<(CryptoScheme, Vec<u8>)>,
    /// Told when the next `unprotect` begins, and what it waits for.
    held: Option<(Sender<()>, Receiver<()>)>,
    /// The same for the next `certificate_trusted`.
    held_trust: Option<(Sender<()>, Receiver<()>)>,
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

    /// From now on `unprotect` finds every message encrypted with OpenPGP
    /// and opens it to `entity`.
    pub(crate) fn opens_as(&self, entity: &[u8]) {
        self.opens_with(CryptoScheme::OpenPgp, entity);
    }

    /// As [`Self::opens_as`], for a message encrypted with `scheme`.
    pub(crate) fn opens_with(&self, scheme: CryptoScheme, entity: &[u8]) {
        script(self).opened = Some((scheme, entity.to_vec()));
    }

    /// Makes the next `unprotect` say that it began, then wait for a word
    /// (or for the sender to go away) before it answers.
    pub(crate) fn hold_next_open(&self) -> (Receiver<()>, Sender<()>) {
        let (begins, began) = channel();
        let (release, released) = channel();
        script(self).held = Some((begins, released));
        (began, release)
    }

    /// [`Self::hold_next_open`] for the next `certificate_trusted`, as when
    /// an issuer does not answer.
    pub(crate) fn hold_next_trust(&self) -> (Receiver<()>, Sender<()>) {
        let (begins, began) = channel();
        let (release, released) = channel();
        script(self).held_trust = Some((begins, released));
        (began, release)
    }
}

/// The key whose public part is `public`: an address, with `+until:SECONDS`
/// after it when the key expires and `+revoked` at the end when it is
/// revoked. Its fingerprint is the address in capitals.
fn key(public: &str, secret: bool) -> KeyMaterial {
    let (stated, revoked) = match public.strip_suffix("+revoked") {
        Some(stated) => (stated, true),
        None => (public, false),
    };
    let (address, expires) = match stated.split_once("+until:") {
        Some((address, at)) => (address, at.parse().ok()),
        None => (stated, None),
    };
    KeyMaterial {
        scheme: CryptoScheme::OpenPgp,
        fingerprint: address.to_ascii_uppercase(),
        addresses: vec![address.to_owned()],
        names: Vec::new(),
        created: 1,
        expires,
        revoked,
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
        let held = script(self).held_trust.take();
        if let Some((begins, released)) = held {
            begins.send(()).ok();
            released.recv().ok();
        }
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
        let held = script(self).held.take();
        if let Some((begins, released)) = held {
            begins.send(()).ok();
            released.recv().ok();
        }
        Ok(script(self)
            .opened
            .clone()
            .map(|(scheme, entity)| Unprotected {
                security: MessageSecurity {
                    scheme,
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
        _secret: &str,
        _revocation: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError> {
        let public = String::from_utf8_lossy(public);
        Ok(key(&format!("{public}+revoked"), true))
    }

    fn set_expiry(
        &self,
        public: &[u8],
        secret: &str,
        expires_in_days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError> {
        UnusedService.set_expiry(public, secret, expires_in_days)
    }

    /// The secret part of a key names its whole public part from then on.
    fn update_secret(&self, _secret: &str, public: &[u8]) -> Result<String, CryptoError> {
        Ok(format!("{SECRET}{}", String::from_utf8_lossy(public)))
    }

    /// The copy that lasts longer, revoked if either is.
    fn renew(&self, held: &[u8], received: &[u8]) -> Result<KeyMaterial, CryptoError> {
        let [held, received] =
            [held, received].map(|public| key(&String::from_utf8_lossy(public), false));
        let revoked = held.revoked || received.revoked;
        let ends = |key: &KeyMaterial| key.expires.unwrap_or(i64::MAX);
        let kept = if ends(&received) > ends(&held) {
            received
        } else {
            held
        };
        Ok(if revoked && !kept.revoked {
            let public = String::from_utf8_lossy(&kept.public);
            key(&format!("{public}+revoked"), false)
        } else {
            kept
        })
    }

    fn revocation_certificate(&self, public: &[u8]) -> Result<String, CryptoError> {
        UnusedService.revocation_certificate(public)
    }
}
