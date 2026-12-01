//! End-to-end encryption for FluxMail's mail engine: OpenPGP (RFC 9580,
//! PGP/MIME RFC 3156, Autocrypt Level 1) and S/MIME 4.0 (RFC 8551), in pure
//! Rust. [`Cryptography`] implements the engine's [`Crypto`] trait.
//!
//! Nothing here touches the network, a keyring or the system clock: keys come
//! and go as bytes through the trait, and time comes from the [`Clock`] the
//! host passes in.

mod mime;
mod pgp;
mod smime;

use std::sync::Arc;

use fluxmail_engine::{
    AutocryptHeader, Clock, Crypto, CryptoError, KeyLookup, KeyMaterial, Protect, SystemClock,
    Unprotected,
};
use fluxmail_proto::{CryptoScheme, MessageSecurity};

use crate::mime::Entity;

/// How many protective layers [`Cryptography::unprotect`] peels: a signed
/// message in an envelope in a signed one is as deep as mail gets.
const LAYERS: u8 = 3;

/// The engine's [`Crypto`], on rPGP and the RustCrypto CMS and X.509 crates.
#[derive(Clone)]
pub struct Cryptography {
    clock: Arc<dyn Clock>,
}

impl Cryptography {
    /// Uses `clock` for key creation and expiry, signature times and
    /// certificate validity.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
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

    fn generate(&self, name: &str, address: &str) -> Result<KeyMaterial, CryptoError> {
        pgp::keys::generate(name, address, self.clock.now())
    }

    fn protect(&self, request: &Protect<'_>) -> Result<Vec<u8>, CryptoError> {
        let now = self.clock.now();
        match request.scheme {
            CryptoScheme::OpenPgp => pgp::protect::protect(request, now),
            CryptoScheme::Smime => smime::protect(request, now),
        }
    }

    fn unprotect(
        &self,
        entity: &[u8],
        sender: Option<&str>,
        keys: &dyn KeyLookup,
    ) -> Result<Option<Unprotected>, CryptoError> {
        open(entity, sender, keys, self.clock.now(), 0)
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

    fn export(&self, scheme: CryptoScheme, public: &[u8]) -> Result<String, CryptoError> {
        match scheme {
            CryptoScheme::OpenPgp => pgp::keys::export(public),
            CryptoScheme::Smime => smime::export(public),
        }
    }
}

/// Opens one layer, then what it holds: a decrypted entity may itself be
/// signed (sign, then encrypt), a signed one may hold an encrypted entity.
fn open(
    raw: &[u8],
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
    depth: u8,
) -> Result<Option<Unprotected>, CryptoError> {
    if depth >= LAYERS {
        return Ok(None);
    }
    let entity = Entity::split(raw);
    let outer = match pgp::unprotect::unprotect(&entity, sender, keys, now)? {
        Some(found) => found,
        None => match smime::unprotect(&entity, sender, keys, now)? {
            Some(found) => found,
            None => return Ok(None),
        },
    };
    let Some(content) = outer.entity.as_deref() else {
        return Ok(Some(outer));
    };
    match open(content, sender, keys, now, depth.saturating_add(1))? {
        Some(inner) => Ok(Some(merge(outer, inner))),
        None => Ok(Some(outer)),
    }
}

/// One verdict for two nested layers: encrypted if either was, decrypted if
/// every encrypted one was, signed by the outermost signature there is, and
/// showing the innermost entity.
fn merge(outer: Unprotected, inner: Unprotected) -> Unprotected {
    let encrypted = outer.security.encrypted || inner.security.encrypted;
    let opened = |security: &MessageSecurity| !security.encrypted || security.decrypted;
    let scheme = if outer.security.encrypted || !inner.security.encrypted {
        outer.security.scheme
    } else {
        inner.security.scheme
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
