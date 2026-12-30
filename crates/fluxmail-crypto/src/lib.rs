//! End-to-end encryption for FluxMail's mail engine: OpenPGP (RFC 9580,
//! PGP/MIME RFC 3156, Autocrypt Level 1) and S/MIME 4.0 (RFC 8551), in pure
//! Rust. [`Cryptography`] implements the engine's [`Crypto`] trait.
//!
//! Nothing here touches the network, a keyring or the system clock: keys come
//! and go as bytes through the trait, time comes from the [`Clock`] the host
//! passes in, and what a certificate points to (an issuer, an OCSP answer, a
//! revocation list) is fetched by the host through [`KeyLookup::fetch`]. The
//! only thing read from the machine is the list of trusted root authorities.

mod mime;
mod pgp;
mod smime;

use std::sync::Arc;

use fluxmail_engine::{
    Authority, AutocryptHeader, AutocryptSetupKey, CertificateUsage, Clock, Crypto, CryptoError,
    Generate, KeyLookup, KeyMaterial, Protect, ProtectFile, Revocation, Revoke, SecretExport,
    SystemClock, Unprotected,
};
use fluxmail_proto::{CryptoScheme, MessageSecurity};

use crate::mime::Entity;

/// How many protective layers [`Cryptography::unprotect`] peels: a signed
/// message in an envelope in a signed one is as deep as mail gets.
const LAYERS: u8 = 3;

/// The name and address of a key to generate, trimmed and checked: the
/// address is a plain `local@domain`, and neither part carries what could
/// break a user id, a certificate subject or a header.
pub(crate) fn check_identity<'a>(
    name: &'a str,
    address: &'a str,
) -> Result<(&'a str, &'a str), CryptoError> {
    let (name, address) = (name.trim(), address.trim());
    let bad = |ch: char| ch.is_control() || matches!(ch, '<' | '>');
    if !address.contains('@') || address.contains(|ch: char| ch.is_whitespace() || bad(ch)) {
        return Err(CryptoError::Malformed(
            "the address is not a plain address".into(),
        ));
    }
    if name.contains(bad) {
        return Err(CryptoError::Malformed(
            "the name contains control characters or angle brackets".into(),
        ));
    }
    Ok((name, address))
}

/// The engine's [`Crypto`], on rPGP and the RustCrypto CMS and X.509 crates.
#[derive(Clone)]
pub struct Cryptography {
    clock: Arc<dyn Clock>,
    /// What was learned about revocation, shared by every clone.
    revocations: Arc<smime::Cache>,
}

impl Cryptography {
    /// Uses `clock` for key creation and expiry, signature times and
    /// certificate validity.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            revocations: Arc::new(smime::Cache::new(Arc::clone(&clock))),
            clock,
        }
    }
}

impl Default for Cryptography {
    /// Reads the system clock.
    fn default() -> Self {
        Self::new(Arc::new(SystemClock))
    }
}

impl std::fmt::Debug for Cryptography {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cryptography").finish_non_exhaustive()
    }
}

/// What a file of key material holds.
enum Format {
    OpenPgp,
    X509,
}

fn format_of(data: &[u8]) -> Format {
    let find = |needle: &[u8]| data.windows(needle.len()).any(|window| window == needle);
    if find(b"-----BEGIN PGP") {
        return Format::OpenPgp;
    }
    if find(b"-----BEGIN ") {
        return Format::X509;
    }
    // Binary: an OpenPGP packet header always has its top bit set; DER
    // (certificates, PKCS #12) starts with a SEQUENCE, 0x30.
    match data.first() {
        Some(byte) if byte & 0x80 != 0 => Format::OpenPgp,
        _ => Format::X509,
    }
}

impl Crypto for Cryptography {
    fn import(
        &self,
        data: &[u8],
        passphrase: Option<&str>,
    ) -> Result<Vec<KeyMaterial>, CryptoError> {
        match format_of(data) {
            Format::OpenPgp => pgp::keys::import(data, passphrase),
            Format::X509 => smime::import(data, passphrase),
        }
    }

    fn generate(&self, request: &Generate<'_>) -> Result<KeyMaterial, CryptoError> {
        let now = self.clock.now();
        match request.scheme {
            CryptoScheme::OpenPgp => pgp::keys::generate(request, now),
            CryptoScheme::Smime => smime::generate(request, now),
        }
    }

    fn seal(
        &self,
        scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError> {
        match scheme {
            CryptoScheme::OpenPgp => pgp::secret::seal(secret, passphrase),
            CryptoScheme::Smime => smime::seal(secret, passphrase),
        }
    }

    fn unseal(
        &self,
        scheme: CryptoScheme,
        secret: &str,
        passphrase: &str,
    ) -> Result<String, CryptoError> {
        match scheme {
            CryptoScheme::OpenPgp => pgp::secret::unseal(secret, passphrase),
            CryptoScheme::Smime => smime::unseal(secret, passphrase),
        }
    }

    fn export_secret(
        &self,
        scheme: CryptoScheme,
        public: &[u8],
        secret: &str,
        passphrase: &str,
    ) -> Result<SecretExport, CryptoError> {
        match scheme {
            CryptoScheme::OpenPgp => pgp::secret::export(secret, passphrase),
            CryptoScheme::Smime => smime::export_secret(public, secret, passphrase),
        }
    }

    fn certificate_request(
        &self,
        name: &str,
        address: &str,
        secret: &str,
    ) -> Result<String, CryptoError> {
        smime::certificate_request(name, address, secret)
    }

    fn certificate_binding(&self, public: &[u8]) -> Result<Option<String>, CryptoError> {
        smime::binding(public)
    }

    fn certificate_usage(&self, public: &[u8]) -> Result<CertificateUsage, CryptoError> {
        smime::certificate_usage(public)
    }

    fn certificate_trusted(
        &self,
        public: &[u8],
        address: &str,
        keys: &dyn KeyLookup,
    ) -> Result<bool, CryptoError> {
        smime::certificate_trusted(public, address, keys, self.clock.now(), &self.revocations)
    }

    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        let now = self.clock.now();
        match request.scheme {
            CryptoScheme::OpenPgp => pgp::protect::protect(request, now),
            CryptoScheme::Smime => smime::protect(request, now),
        }
    }

    fn protect_file(&self, request: &ProtectFile<'_>) -> Result<Vec<u8>, CryptoError> {
        match request.scheme {
            CryptoScheme::OpenPgp => pgp::protect::protect_file(request, self.clock.now()),
            CryptoScheme::Smime => Err(CryptoError::Unsupported(
                "S/MIME has no inline form to protect a file in".into(),
            )),
        }
    }

    fn unprotect(
        &self,
        entity: &[u8],
        sender: Option<&str>,
        keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        open(entity, sender, keys, self.clock.now(), &self.revocations, 0)
    }

    fn autocrypt_header(
        &self,
        address: &str,
        public: &[u8],
        prefer_encrypt: bool,
    ) -> Result<String, CryptoError> {
        pgp::autocrypt::header(address, public, prefer_encrypt, self.clock.now())
    }

    fn autocrypt_parse(&self, header: &str) -> Result<AutocryptHeader, CryptoError> {
        pgp::autocrypt::parse(header, self.clock.now())
    }

    fn discovered_keys(&self, data: &[u8], address: &str) -> Result<Vec<KeyMaterial>, CryptoError> {
        pgp::keys::discovered(data, address, self.clock.now())
    }

    fn autocrypt_setup_seal(
        &self,
        secret: &str,
        prefer_encrypt: bool,
        setup_code: &str,
    ) -> Result<String, CryptoError> {
        pgp::setup::seal(secret, prefer_encrypt, setup_code)
    }

    fn autocrypt_setup_open(
        &self,
        message: &str,
        setup_code: &str,
    ) -> Result<AutocryptSetupKey, CryptoError> {
        pgp::setup::open(message, setup_code)
    }

    fn export(&self, scheme: CryptoScheme, public: &[u8]) -> Result<String, CryptoError> {
        match scheme {
            CryptoScheme::OpenPgp => pgp::keys::export(public),
            CryptoScheme::Smime => smime::export(public),
        }
    }

    fn authorities(&self, data: &[u8]) -> Result<Vec<Authority>, CryptoError> {
        smime::authorities(data)
    }

    fn certificate_revocation(
        &self,
        public: &[u8],
        keys: &dyn KeyLookup,
    ) -> Result<Revocation, CryptoError> {
        smime::certificate_revocation(public, keys, self.clock.now(), &self.revocations)
    }

    fn revoke(
        &self,
        public: &[u8],
        secret: &str,
        revocation: &Revoke<'_>,
    ) -> Result<KeyMaterial, CryptoError> {
        pgp::lifecycle::revoke(public, secret, revocation, self.clock.now())
    }

    fn set_expiry(
        &self,
        public: &[u8],
        secret: &str,
        expires_in_days: Option<u32>,
    ) -> Result<KeyMaterial, CryptoError> {
        pgp::lifecycle::set_expiry(public, secret, expires_in_days, self.clock.now())
    }

    fn update_secret(&self, secret: &str, public: &[u8]) -> Result<String, CryptoError> {
        pgp::lifecycle::update_secret(secret, public)
    }

    fn renew(&self, held: &[u8], received: &[u8]) -> Result<KeyMaterial, CryptoError> {
        pgp::keys::renew(held, received)
    }

    fn revocation_certificate(&self, public: &[u8]) -> Result<String, CryptoError> {
        pgp::lifecycle::revocation_certificate(public)
    }
}

/// Opens one layer, then what it holds: a decrypted entity may itself be
/// signed (sign, then encrypt), a signed one may hold an encrypted entity.
fn open(
    raw: &[u8],
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
    cache: &smime::Cache,
    depth: u8,
) -> Result<Option<Unprotected>, CryptoError> {
    if depth >= LAYERS {
        return Ok(None);
    }
    let entity = Entity::split(raw);
    let outer = match pgp::unprotect::unprotect(&entity, sender, keys, now)? {
        // Inline PGP opened every part that held some: what is left holds
        // nothing more, and a part that no key opens would be asked again.
        Some(layer) if layer.inline => {
            let mut opened = layer.opened;
            // Only the message itself has headers nothing protected; a
            // payload's own are kept.
            if depth == 0 {
                opened.entity = opened.entity.map(pgp::unprotect::without_message_headers);
            }
            return Ok(Some(opened));
        }
        Some(layer) => layer.opened,
        None => match smime::unprotect(&entity, sender, keys, now, cache)? {
            Some(found) => found,
            None => return Ok(None),
        },
    };
    let Some(content) = outer.entity.as_deref() else {
        return Ok(Some(outer));
    };
    match open(content, sender, keys, now, cache, depth.saturating_add(1))? {
        Some(inner) => Ok(Some(merge(outer, inner))),
        None => Ok(Some(outer)),
    }
}

/// One verdict for two nested layers: encrypted if either was, decrypted if
/// every encrypted one was, signed by the outermost signature there is, and
/// showing the innermost entity. Where both are encrypted and one with
/// S/MIME, that is the scheme: its usual cipher does not show that somebody
/// changed the content, and what the message may load depends on it.
fn merge(outer: Unprotected, inner: Unprotected) -> Unprotected {
    let encrypted = outer.security.encrypted || inner.security.encrypted;
    let opened = |security: &MessageSecurity| !security.encrypted || security.decrypted;
    let scheme = if inner.security.encrypted
        && (!outer.security.encrypted || inner.security.scheme == CryptoScheme::Smime)
    {
        inner.security.scheme
    } else {
        outer.security.scheme
    };
    Unprotected {
        security: MessageSecurity {
            scheme,
            encrypted,
            decrypted: encrypted && opened(&outer.security) && opened(&inner.security),
            signature: outer.security.signature.or(inner.security.signature),
        },
        entity: inner.entity,
        learned: outer.learned.or(inner.learned),
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::Unprotected;
    use fluxmail_proto::{CryptoScheme, MessageSecurity};

    #[test]
    fn smime_encryption_shows_through_an_openpgp_layer_around_or_in_it() {
        let layer = |scheme| Unprotected {
            security: MessageSecurity {
                scheme,
                encrypted: true,
                decrypted: true,
                signature: None,
            },
            entity: Some(Vec::new()),
            learned: None,
        };
        for (outer, inner) in [
            (CryptoScheme::OpenPgp, CryptoScheme::Smime),
            (CryptoScheme::Smime, CryptoScheme::OpenPgp),
        ] {
            let found = super::merge(layer(outer), layer(inner));
            assert_eq!(found.security.scheme, CryptoScheme::Smime);
        }
    }
}
