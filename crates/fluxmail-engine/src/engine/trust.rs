//! S/MIME trust: the certificate authorities a person adds and the single
//! certificates they trust for one address, on top of the authorities the
//! system already trusts. Signature checking reads both through
//! [`KeyLookup::trust`](crate::KeyLookup::trust).

use fluxmail_proto::{Event, SmimeTrust, TrustedCertificate};

use super::Engine;
use crate::{Error, StoredSmimeTrust};

impl Engine {
    pub(super) fn smime_trust(&self) -> Result<SmimeTrust, Error> {
        Ok(describe(self.shared.lock()?.smime_trust()?))
    }

    pub(super) fn add_smime_authority(&self, pem: &str) -> Result<(), Error> {
        let authorities = self.shared.crypto.authorities(pem.as_bytes())?;
        if authorities.is_empty() {
            return Err(Error::InvalidCertificate(
                "the text holds no certificate".to_owned(),
            ));
        }
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let mut storage = self.shared.lock()?;
        for authority in &authorities {
            storage.put_smime_authority(authority)?;
        }
        announce(&storage)
    }

    pub(super) fn remove_smime_authority(&self, sha256: &str) -> Result<(), Error> {
        let digest = fingerprint(sha256)?;
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let mut storage = self.shared.lock()?;
        if !storage.delete_smime_authority(&digest)? {
            return Err(Error::AuthorityNotFound(digest));
        }
        announce(&storage)
    }

    pub(super) fn trust_smime_certificate(
        &self,
        fingerprint_text: &str,
        address: &str,
    ) -> Result<(), Error> {
        let trust = TrustedCertificate {
            fingerprint: fingerprint(fingerprint_text)?,
            address: plain_address(address)?,
        };
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let mut storage = self.shared.lock()?;
        storage.put_smime_trust(&trust)?;
        announce(&storage)
    }

    pub(super) fn untrust_smime_certificate(
        &self,
        fingerprint_text: &str,
        address: &str,
    ) -> Result<(), Error> {
        let fingerprint = fingerprint(fingerprint_text)?;
        let address = plain_address(address)?;
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let mut storage = self.shared.lock()?;
        if !storage.delete_smime_trust(&fingerprint, &address)? {
            return Err(Error::TrustNotFound {
                fingerprint,
                address,
            });
        }
        announce(&storage)
    }
}

fn announce(storage: &crate::shared::Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::SmimeTrustChanged(describe(storage.smime_trust()?)));
    Ok(())
}

fn describe(stored: StoredSmimeTrust) -> SmimeTrust {
    SmimeTrust {
        authorities: stored
            .authorities
            .into_iter()
            .map(|authority| authority.info)
            .collect(),
        certificates: stored.certificates,
    }
}

/// A SHA-256 as 64 hexadecimal digits, which may be separated by colons or
/// spaces, in any case; uppercase without separators.
pub(super) fn fingerprint(text: &str) -> Result<String, Error> {
    let digits: String = text
        .chars()
        .filter(|ch| !matches!(ch, ':' | ' '))
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if digits.len() == 64 && digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        Ok(digits)
    } else {
        Err(Error::InvalidFingerprint)
    }
}

/// A plain `local@domain` address, lowercase.
pub(super) fn plain_address(address: &str) -> Result<String, Error> {
    let address = address.trim().to_lowercase();
    let plain = address
        .split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
        && !address
            .contains(|ch: char| ch.is_whitespace() || ch.is_control() || "<>,;".contains(ch));
    if plain {
        Ok(address)
    } else {
        Err(Error::InvalidDirectory(format!(
            "{address:?} is not a plain address"
        )))
    }
}
