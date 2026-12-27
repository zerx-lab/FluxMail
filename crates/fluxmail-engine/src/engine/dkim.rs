//! DKIM signing keys of identities, and signing what the outbox sends.
//!
//! An identity's setup (domain, selector, algorithm, the record to publish)
//! lives in storage; its private key lives in the secret store. Both change
//! under [`Shared::key_changes`], which also serializes the key flows of
//! [`keys`](super::keys), so a signature never meets a half-replaced key.

use fluxmail_proto::{AccountId, DkimKeyConfig, DkimKeySource, DkimPublication, IdentityId};

use super::{Engine, keys};
use crate::shared::Shared;
use crate::{DkimSetup, DkimSigner, Error, SecretSlot};

/// The longest a DNS name may be, in characters.
const MAX_NAME: usize = 253;
const MAX_LABEL: usize = 63;

impl Engine {
    /// The identity's DKIM setup and the TXT record that publishes its
    /// key; `None` when the identity does not sign.
    pub(super) fn dkim_key(&self, identity: IdentityId) -> Result<Option<DkimKeyConfig>, Error> {
        let storage = self.shared.lock()?;
        storage
            .identity(identity)?
            .ok_or(Error::IdentityNotFound(identity))?;
        Ok(storage.dkim_setup(identity)?.map(config))
    }

    /// Whether DNS holds the identity's record. No lock is held while it
    /// is asked.
    pub(super) fn dkim_publication(&self, identity: IdentityId) -> Result<DkimPublication, Error> {
        let (account, setup) = {
            let storage = self.shared.lock()?;
            let account = storage
                .identity(identity)?
                .ok_or(Error::IdentityNotFound(identity))?
                .account;
            (account, storage.dkim_setup(identity)?)
        };
        let key = setup.map(config).ok_or(Error::DkimKeyMissing(identity))?;
        let _scope = self.shared.network.enter(account);
        Ok(self
            .shared
            .mail_auth
            .dkim_publication(&key.record_name, &key.record_value)?)
    }

    /// Makes the identity sign with a new or imported key, replacing an
    /// earlier one.
    pub(super) fn set_dkim_key(
        &self,
        identity: IdentityId,
        domain: &str,
        selector: &str,
        source: DkimKeySource,
    ) -> Result<(), Error> {
        let shared = &self.shared;
        let held = shared
            .lock()?
            .identity(identity)?
            .ok_or(Error::IdentityNotFound(identity))?;
        let domain = signing_domain(held.address.as_str(), domain)?;
        let selector = signing_selector(selector)?;
        // Generating an RSA key takes a while: no lock is held.
        let key = shared.mail_auth.create_dkim_key(&source)?;
        let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        let slot = SecretSlot::DkimKey(identity);
        let previous = shared.secrets.get(slot)?;
        shared.secrets.set(slot, &key.private_key)?;
        let setup = DkimSetup {
            identity,
            domain,
            selector,
            algorithm: key.algorithm,
            record: key.record,
        };
        let stored = shared.lock()?.put_dkim_setup(&setup);
        match stored {
            Ok(true) => Ok(()),
            Ok(false) => {
                put_back(shared, slot, previous.as_deref());
                Err(Error::IdentityNotFound(identity))
            }
            Err(error) => {
                put_back(shared, slot, previous.as_deref());
                Err(error.into())
            }
        }
    }

    /// Makes the identity stop signing and forgets its key.
    pub(super) fn remove_dkim_key(&self, identity: IdentityId) -> Result<(), Error> {
        let shared = &self.shared;
        let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        shared
            .lock()?
            .identity(identity)?
            .ok_or(Error::IdentityNotFound(identity))?;
        let slot = SecretSlot::DkimKey(identity);
        let secret = shared.secrets.get(slot)?;
        shared.secrets.delete(slot)?;
        let deleted = shared.lock()?.delete_dkim_setup(identity);
        if let Err(error) = deleted {
            put_back(shared, slot, secret.as_deref());
            return Err(error.into());
        }
        Ok(())
    }
}

/// `raw` with the DKIM signature of the account's identity that sends
/// as `from`, when that identity has a key; `raw` itself otherwise. The
/// message is final: protection (encryption, a signature) has been
/// applied, and nothing changes it before it reaches the server.
pub(super) fn dkim_sign(
    shared: &Shared,
    account: AccountId,
    from: &str,
    raw: Vec<u8>,
) -> Result<Vec<u8>, Error> {
    let serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let setup = {
        let storage = shared.lock()?;
        let mut found = None;
        for identity in storage.identities(Some(account))? {
            if identity.address.as_str().eq_ignore_ascii_case(from)
                && let Some(setup) = storage.dkim_setup(identity.id)?
            {
                found = Some(setup);
                break;
            }
        }
        found
    };
    let Some(setup) = setup else {
        return Ok(raw);
    };
    let key = shared
        .secrets
        .get(SecretSlot::DkimKey(setup.identity))?
        .ok_or(Error::DkimKeyMissing(setup.identity))?;
    drop(serial);
    Ok(shared.mail_auth.dkim_sign(
        &raw,
        &DkimSigner {
            domain: &setup.domain,
            selector: &setup.selector,
            algorithm: setup.algorithm,
            private_key: &key,
        },
    )?)
}

fn config(setup: DkimSetup) -> DkimKeyConfig {
    DkimKeyConfig {
        identity: setup.identity,
        record_name: format!("{}._domainkey.{}", setup.selector, setup.domain),
        domain: setup.domain,
        selector: setup.selector,
        algorithm: setup.algorithm,
        record_value: setup.record,
    }
}

/// Puts the secret back as it was before a change that failed.
fn put_back(shared: &crate::shared::Shared, slot: SecretSlot, previous: Option<&str>) {
    match previous {
        Some(secret) => keys::restore_secret(shared, slot, secret),
        None => keys::forget_secret(shared, slot),
    }
}

/// The signing domain (`d=`): lowercase, the domain of the identity's
/// address or a parent of it (RFC 6376 §3.5 lets the signing identity be
/// in the domain or below it).
fn signing_domain(address: &str, domain: &str) -> Result<String, Error> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels_valid = domain.split('.').count() >= 2 && labels(&domain);
    if !labels_valid {
        return Err(Error::InvalidDkimSetup(
            "the signing domain is not a domain name".to_owned(),
        ));
    }
    let own = address
        .rsplit_once('@')
        .map_or("", |(_, host)| host)
        .to_ascii_lowercase();
    if own != domain && !own.ends_with(&format!(".{domain}")) {
        return Err(Error::InvalidDkimSetup(format!(
            "the signing domain must be the domain of {address} or a parent of it"
        )));
    }
    Ok(domain)
}

/// The selector: one or more labels, lowercase.
fn signing_selector(selector: &str) -> Result<String, Error> {
    let selector = selector.trim().to_ascii_lowercase();
    if !labels(&selector) {
        return Err(Error::InvalidDkimSetup(
            "the selector is not made of DNS labels (letters, digits and hyphens)".to_owned(),
        ));
    }
    Ok(selector)
}

/// Whether `name` is dot-separated host labels: letters, digits and inner
/// hyphens.
fn labels(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        })
}

#[cfg(test)]
mod tests;
