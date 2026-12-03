//! The engine's side of the conversation, faked: a key store answering
//! [`KeyLookup`], a fixed clock and the fixture files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use fluxmail_crypto::Cryptography;
use fluxmail_engine::{
    CertificateTrust, Clock, Crypto, CryptoError, Fetch, KeyLookup, KeyMaterial, KeyQuery,
    StoredKey,
};
use fluxmail_proto::{CryptoScheme, TrustedCertificate};

/// 2027-01-15: after every fixture was made, long before any of them expire.
pub const NOW: i64 = 1_800_000_000;

pub struct FixedClock(pub i64);

impl Clock for FixedClock {
    fn now(&self) -> i64 {
        self.0
    }
}

pub fn crypto() -> Cryptography {
    crypto_at(NOW)
}

pub fn crypto_at(now: i64) -> Cryptography {
    Cryptography::new(Arc::new(FixedClock(now)))
}

pub fn fixture(path: &str) -> Vec<u8> {
    let full = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path);
    std::fs::read(&full).unwrap_or_else(|error| panic!("{}: {error}", full.display()))
}

pub fn fixture_text(path: &str) -> String {
    String::from_utf8(fixture(path)).unwrap()
}

/// What the fixtures protect, with the line endings a message carries.
pub fn inner() -> Vec<u8> {
    fixture("smime/inner.txt")
}

struct Entry {
    scheme: CryptoScheme,
    addresses: Vec<String>,
    fingerprint: String,
    key: StoredKey,
}

/// The engine's key store: `own` secrets, keys it trusts for an address
/// (`held`) and keys it only knows by fingerprint (`known`).
#[derive(Default)]
pub struct Ring {
    own: Vec<Entry>,
    held: Vec<Entry>,
    known: Vec<Entry>,
    /// What the person decided: certificates trusted for an address, and the
    /// authorities (DER) they added.
    trusted: Vec<TrustedCertificate>,
    authorities: Vec<Vec<u8>>,
    /// What the host's fetcher answers by URL, and the URLs it was asked.
    served: HashMap<String, Vec<u8>>,
    requested: RefCell<Vec<String>>,
    /// Fingerprints of held keys the person never verified.
    unverified: Vec<String>,
}

impl Ring {
    pub fn new() -> Self {
        Self::default()
    }

    fn entry(material: &KeyMaterial) -> Entry {
        Entry {
            scheme: material.scheme,
            addresses: material.addresses.clone(),
            fingerprint: material.fingerprint.clone(),
            key: stored(material),
        }
    }

    /// An account's own key: opens messages for it.
    pub fn own(mut self, material: &KeyMaterial) -> Self {
        self.own.push(Self::entry(material));
        self
    }

    /// A correspondent's key the engine trusts for its addresses.
    pub fn held(mut self, material: &KeyMaterial) -> Self {
        self.held.push(Self::entry(material));
        self
    }

    /// A correspondent's certificate the person trusts for each of its
    /// addresses (and so the engine holds it for them).
    pub fn trusted(mut self, material: &KeyMaterial) -> Self {
        for address in &material.addresses {
            self.trusted.push(TrustedCertificate {
                fingerprint: material.fingerprint.clone(),
                address: address.clone(),
            });
        }
        self.held(material)
    }

    /// A certificate authority the person added (DER).
    pub fn authority(mut self, der: &[u8]) -> Self {
        self.authorities.push(der.to_vec());
        self
    }

    /// Makes the fetcher answer `body` at `url`.
    pub fn serving(mut self, url: &str, body: &[u8]) -> Self {
        self.served.insert(url.to_owned(), body.to_vec());
        self
    }

    /// The URLs the library asked the fetcher for, in order.
    pub fn requested(&self) -> Vec<String> {
        self.requested.borrow().clone()
    }

    /// A held key the engine learned by itself and the person did not verify.
    pub fn unverified(mut self, material: &KeyMaterial) -> Self {
        self.unverified.push(material.fingerprint.clone());
        self
    }

    /// A key found by fingerprint only (it rode along with a message).
    pub fn known(mut self, material: &KeyMaterial) -> Self {
        self.known.push(Self::entry(material));
        self
    }
}

impl KeyLookup for Ring {
    fn own(&self, scheme: CryptoScheme) -> Result<Vec<StoredKey>, CryptoError> {
        Ok(self
            .own
            .iter()
            .filter(|entry| entry.scheme == scheme)
            .map(|entry| entry.key.clone())
            .collect())
    }

    fn find(
        &self,
        scheme: CryptoScheme,
        query: KeyQuery<'_>,
    ) -> Result<Vec<StoredKey>, CryptoError> {
        let matches: Vec<&Entry> = match query {
            KeyQuery::Address(address) => self
                .held
                .iter()
                .filter(|entry| entry.addresses.iter().any(|known| known == address))
                .collect(),
            KeyQuery::Fingerprint(fingerprint) => self
                .own
                .iter()
                .chain(&self.held)
                .chain(&self.known)
                .filter(|entry| entry.fingerprint == fingerprint)
                .collect(),
        };
        Ok(matches
            .into_iter()
            .filter(|entry| entry.scheme == scheme)
            .map(|entry| entry.key.clone())
            .collect())
    }

    fn verified(&self, _: CryptoScheme, fingerprint: &str) -> Result<bool, CryptoError> {
        Ok(!self.unverified.iter().any(|known| known == fingerprint))
    }

    fn trust(&self) -> Result<CertificateTrust, CryptoError> {
        Ok(CertificateTrust {
            authorities: self.authorities.clone(),
            certificates: self.trusted.clone(),
        })
    }

    fn fetch(&self, request: Fetch<'_>) -> Result<Vec<u8>, CryptoError> {
        let (Fetch::Issuer { url } | Fetch::Ocsp { url, .. } | Fetch::Crl { url }) = request;
        self.requested.borrow_mut().push(url.to_owned());
        self.served
            .get(url)
            .cloned()
            .ok_or_else(|| CryptoError::Lookup(format!("nothing at {url}")))
    }
}

pub fn stored(material: &KeyMaterial) -> StoredKey {
    StoredKey {
        public: material.public.clone(),
        secret: material.secret.clone(),
    }
}

/// The public part alone, as a correspondent's key.
pub fn public_only(material: &KeyMaterial) -> KeyMaterial {
    KeyMaterial {
        secret: None,
        ..material.clone()
    }
}

/// Imports the only key in `data`.
pub fn import_one(data: &[u8], passphrase: Option<&str>) -> KeyMaterial {
    let mut keys = crypto().import(data, passphrase).unwrap();
    assert_eq!(keys.len(), 1, "{keys:?}");
    keys.remove(0)
}

/// The header lines and body of an entity.
pub fn split(entity: &[u8]) -> (String, String) {
    let text = String::from_utf8_lossy(entity).into_owned();
    match text.split_once("\r\n\r\n") {
        Some((head, body)) => (head.to_owned(), body.to_owned()),
        None => (text, String::new()),
    }
}
