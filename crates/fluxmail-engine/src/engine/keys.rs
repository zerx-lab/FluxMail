//! Key storage and MIME protection for OpenPGP, Autocrypt and S/MIME.

use std::collections::HashSet;
use std::sync::Arc;

use fluxmail_proto::{
    AccountId, AutocryptPreference, Bytes, CryptoScheme, DiscoveredKey, EmailAddress, Event,
    KeyGeneration, KeyId, KeyImport, KeyInfo, KeyOrigin, KeyRevocationReason, MessageBody,
    MessageId, PartId, ProtectedHeaders, Protection, SecretKeyExport, SecretKeyFormat,
    SignatureStatus,
};

use super::Engine;
use crate::compose::{self, Outgoing};
use crate::parse;
use crate::shared::{Locked, Shared};
use crate::{
    AutocryptPeer, CertificateTrust, CryptoError, Error, Fetch, Generate, HeldKey, KeyLookup,
    KeyMaterial, KeyQuery, NewKey, Protect, ProtectFile, Revocation, Revoke, SecretSlot, Storage,
    StoredKey, Unprotected,
};

mod autocrypt;
mod publish;
mod wks;

pub(super) const PROTECTED_PART: &str = "secure:";

impl Engine {
    pub(super) fn keys(&self) -> Result<Vec<KeyInfo>, Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        Ok(self.shared.lock()?.keys()?)
    }

    /// Records that the person verified the key with this fingerprint (an
    /// OpenPGP fingerprint or an S/MIME certificate's SHA-256), or takes it
    /// back.
    pub(super) fn set_key_verified(&self, fingerprint: &str, verified: bool) -> Result<(), Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let found = [CryptoScheme::OpenPgp, CryptoScheme::Smime]
            .into_iter()
            .find_map(|scheme| storage.key_by_fingerprint(scheme, fingerprint).transpose())
            .transpose()?;
        let held = found.ok_or_else(|| {
            CryptoError::Unusable(format!("no key with the fingerprint {fingerprint}"))
        })?;
        let verified_at = verified.then_some(now);
        if held.info.verification.is_verified() == verified {
            return Ok(());
        }
        storage
            .set_key_verified(held.info.id, verified_at)?
            .ok_or(Error::KeyNotFound(held.info.id))?;
        announce_keys(&storage)
    }

    /// What the account's own `Autocrypt` header says about mutual
    /// encryption.
    pub(super) fn autocrypt_preference(
        &self,
        account: AccountId,
    ) -> Result<AutocryptPreference, Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        Ok(if storage.autocrypt_prefer_encrypt(account)? {
            AutocryptPreference::Mutual
        } else {
            AutocryptPreference::NoPreference
        })
    }

    pub(super) fn set_autocrypt_preference(
        &self,
        account: AccountId,
        preference: AutocryptPreference,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let mutual = preference == AutocryptPreference::Mutual;
        if storage.set_autocrypt_prefer_encrypt(account, mutual)? {
            Ok(())
        } else {
            Err(Error::AccountNotFound(account))
        }
    }

    /// A new Setup Code for an Autocrypt Setup Message: 36 digits in nine
    /// blocks of four, joined by dashes (Autocrypt Level 1, section 4.4).
    pub(super) fn autocrypt_setup_code(&self) -> Result<String, Error> {
        let mut code = String::with_capacity(44);
        for block in 0..9 {
            if block > 0 {
                code.push('-');
            }
            for _ in 0..4 {
                code.push(random_digit()?);
            }
        }
        Ok(code)
    }

    /// The OpenPGP keys the address's Web Key Directory or the keyserver
    /// serves for it, found now and not stored.
    pub(super) fn discover_keys(
        &self,
        address: &EmailAddress,
    ) -> Result<Vec<DiscoveredKey>, Error> {
        let found = discovery::lookup(&self.shared, address)?;
        let storage = self.shared.lock()?;
        found
            .into_iter()
            .map(|found| {
                let held = storage
                    .key_by_fingerprint(CryptoScheme::OpenPgp, &found.key.fingerprint)?
                    .is_some();
                Ok(DiscoveredKey {
                    fingerprint: found.key.fingerprint,
                    addresses: found.key.addresses,
                    names: found.key.names,
                    created: found.key.created,
                    expires: found.key.expires,
                    origin: found.origin,
                    held,
                })
            })
            .collect()
    }

    pub(super) fn import_discovered_key(
        &self,
        address: &EmailAddress,
        fingerprint: &str,
    ) -> Result<(), Error> {
        discovery::import(&self.shared, address, fingerprint)
    }

    pub(super) fn export_key(&self, id: KeyId) -> Result<String, Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if key.info.pending {
            return Err(CryptoError::Unusable(
                "the key pair awaits its certificate: there is nothing to share yet".into(),
            )
            .into());
        }
        Ok(self.shared.crypto.export(key.info.scheme, &key.public)?)
    }

    pub(super) fn import_key(&self, import: KeyImport) -> Result<(), Error> {
        let keys = self
            .shared
            .crypto
            .import(&import.data.0, import.passphrase.as_deref())?;
        self.keep_keys(keys, import.account, KeyOrigin::Imported)
    }

    pub(super) fn generate_key(
        &self,
        account: AccountId,
        options: KeyGeneration,
    ) -> Result<(), Error> {
        if options.passphrase.as_deref().is_some_and(str::is_empty) {
            return Err(CryptoError::Malformed("the passphrase is empty".into()).into());
        }
        let storage = self.shared.lock()?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let identities = storage.identities(Some(account))?;
        drop(storage);
        let identity = match options.identity {
            Some(id) => Some(
                identities
                    .iter()
                    .find(|identity| identity.id == id)
                    .ok_or(Error::IdentityNotFound(id))?,
            ),
            None => identities.iter().find(|identity| identity.is_default),
        };
        let (name, address) = match identity {
            Some(identity) => (&identity.name, &identity.address),
            None => (&row.display_name, &row.address),
        };
        let material = self.shared.crypto.generate(&Generate {
            scheme: options.scheme,
            name,
            address: address.as_str(),
            algorithm: options.algorithm,
            expires_in_days: options.expires_in_days,
            version: options.version,
        })?;
        let (mut new, secret) = new_key(material, Some(account), KeyOrigin::Generated);
        new.pending = options.scheme == CryptoScheme::Smime;
        let secret = match (secret, options.passphrase.as_deref()) {
            (Some(secret), Some(passphrase)) => {
                new.protected = true;
                Some(
                    self.shared
                        .crypto
                        .seal(options.scheme, &secret, passphrase)?,
                )
            }
            (secret, _) => secret,
        };
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        store_key(&self.shared, new, secret)?;
        announce_keys(&self.shared.lock()?)
    }

    pub(super) fn export_secret_key(
        &self,
        id: KeyId,
        passphrase: &str,
    ) -> Result<SecretKeyExport, Error> {
        if passphrase.is_empty() {
            return Err(CryptoError::Malformed("the backup passphrase is empty".into()).into());
        }
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        let secret = require_secret(&self.shared, &key.info)?;
        let export =
            self.shared
                .crypto
                .export_secret(key.info.scheme, &key.public, &secret, passphrase)?;
        let extension = match export.format {
            SecretKeyFormat::OpenPgpArmor => "asc",
            SecretKeyFormat::Pkcs12 => "p12",
        };
        let short: String = key.info.fingerprint.chars().take(16).collect();
        Ok(SecretKeyExport {
            format: export.format,
            filename: format!("{short}-secret.{extension}"),
            data: Bytes(export.data),
        })
    }

    pub(super) fn certificate_request(&self, id: KeyId) -> Result<String, Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if key.info.scheme != CryptoScheme::Smime {
            return Err(CryptoError::Unsupported(
                "a certificate request for an OpenPGP key".into(),
            )
            .into());
        }
        let address = key
            .info
            .addresses
            .first()
            .ok_or_else(|| CryptoError::Unusable("the key has no address".into()))?;
        let secret = require_secret(&self.shared, &key.info)?;
        let name = key.info.names.first().map_or("", String::as_str);
        Ok(self
            .shared
            .crypto
            .certificate_request(name, address, &secret)?)
    }

    pub(super) fn unlock_key(&self, id: KeyId, passphrase: &str) -> Result<(), Error> {
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if !key.info.protected {
            return Err(
                CryptoError::Unusable("the key is not protected by a passphrase".into()).into(),
            );
        }
        let sealed = self
            .shared
            .secrets
            .get(SecretSlot::PrivateKey(id))?
            .ok_or_else(|| CryptoError::Unusable("the key has no secret part".into()))?;
        // Deriving the key from the passphrase takes a while: nothing is
        // held meanwhile.
        let secret = self
            .shared
            .crypto
            .unseal(key.info.scheme, &sealed, passphrase)?;
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        if self.shared.lock()?.key(id)?.is_none() {
            return Err(Error::KeyNotFound(id));
        }
        self.shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .insert(id, secret);
        Ok(())
    }

    pub(super) fn lock_key(&self, id: KeyId) -> Result<(), Error> {
        self.shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .remove(&id);
        Ok(())
    }

    /// Revokes an OpenPGP key of the person's own: the revocation is made
    /// with its unlocked secret part and kept in the public and the stored
    /// secret key.
    pub(super) fn revoke_key(
        &self,
        id: KeyId,
        reason: KeyRevocationReason,
        description: &str,
    ) -> Result<(), Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.own_openpgp_key(id)?;
        if key.info.revoked {
            return Err(CryptoError::Unusable("the key is already revoked".into()).into());
        }
        let secret = require_secret(&self.shared, &key.info)?;
        let revised = self.shared.crypto.revoke(
            &key.public,
            &secret,
            &Revoke {
                reason,
                description,
            },
        )?;
        keep_revised(&self.shared, &key, revised)
    }

    /// Dates an OpenPGP key of the person's own to expire `expires_in_days`
    /// from now, or never: its self-signatures are made again with its
    /// unlocked secret part.
    pub(super) fn set_key_expiry(
        &self,
        id: KeyId,
        expires_in_days: Option<u32>,
    ) -> Result<(), Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.own_openpgp_key(id)?;
        if key.info.revoked {
            return Err(CryptoError::Unusable(
                "the key is revoked: its expiry cannot be changed".into(),
            )
            .into());
        }
        let secret = require_secret(&self.shared, &key.info)?;
        let revised = self
            .shared
            .crypto
            .set_expiry(&key.public, &secret, expires_in_days)?;
        keep_revised(&self.shared, &key, revised)
    }

    /// Protects the secret part of a key of the person's own with `new`, or
    /// with `None` takes the protection off; `current` opens a key that is
    /// protected now. The key is locked afterwards.
    pub(super) fn change_key_passphrase(
        &self,
        id: KeyId,
        current: Option<&str>,
        new: Option<&str>,
    ) -> Result<(), Error> {
        if new.is_some_and(str::is_empty) {
            return Err(CryptoError::Malformed("the passphrase is empty".into()).into());
        }
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if !key.info.secret {
            return Err(CryptoError::Unusable("the key has no secret part".into()).into());
        }
        if !key.info.protected && new.is_none() {
            return Ok(());
        }
        let slot = SecretSlot::PrivateKey(id);
        let stored = self
            .shared
            .secrets
            .get(slot)?
            .ok_or_else(|| CryptoError::Unusable("the key has no secret part".into()))?;
        // Deriving keys from passphrases takes a while: nothing is held
        // meanwhile.
        let scheme = key.info.scheme;
        let plain = if key.info.protected {
            let current = current.ok_or(CryptoError::PassphraseRequired)?;
            self.shared.crypto.unseal(scheme, &stored, current)?
        } else {
            stored.clone()
        };
        let next = match new {
            Some(passphrase) => self.shared.crypto.seal(scheme, &plain, passphrase)?,
            None => plain,
        };
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let held = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if self.shared.secrets.get(slot)?.as_deref() != Some(stored.as_str()) {
            return Err(CryptoError::Unusable(
                "the key changed while its passphrase was being changed: try again".into(),
            )
            .into());
        }
        let mut changed = held_as_new(&held);
        changed.protected = new.is_some();
        replace_with_secret(&self.shared, id, changed, &next, Some(stored))?;
        self.shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .remove(&id);
        announce_keys(&self.shared.lock()?)
    }

    /// The armored revocation certificate of a revoked OpenPGP key.
    pub(super) fn revocation_certificate(&self, id: KeyId) -> Result<String, Error> {
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if key.info.scheme != CryptoScheme::OpenPgp {
            return Err(CryptoError::Unsupported(
                "a revocation certificate for an S/MIME key".into(),
            )
            .into());
        }
        if !key.info.revoked {
            return Err(CryptoError::Unusable("the key is not revoked".into()).into());
        }
        Ok(self.shared.crypto.revocation_certificate(&key.public)?)
    }

    /// The key with `id`, which must be an OpenPGP key whose secret part the
    /// person holds.
    fn own_openpgp_key(&self, id: KeyId) -> Result<HeldKey, Error> {
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        if key.info.scheme != CryptoScheme::OpenPgp || !key.info.secret {
            return Err(CryptoError::Unusable(
                "only an OpenPGP key of your own can be changed this way".into(),
            )
            .into());
        }
        Ok(key)
    }

    pub(super) fn remove_key(&self, id: KeyId) -> Result<(), Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let key = self.shared.lock()?.key(id)?.ok_or(Error::KeyNotFound(id))?;
        let slot = SecretSlot::PrivateKey(id);
        let secret = if key.info.secret {
            let secret = self.shared.secrets.get(slot)?;
            self.shared.secrets.delete(slot)?;
            secret
        } else {
            None
        };
        let mut storage = self.shared.lock()?;
        if let Err(error) = storage.delete_key(id) {
            drop(storage);
            if let Some(secret) = secret {
                restore_secret(&self.shared, slot, &secret);
            }
            return Err(error.into());
        }
        self.shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .remove(&id);
        announce_keys(&storage)
    }

    fn keep_keys(
        &self,
        keys: Vec<KeyMaterial>,
        account: Option<AccountId>,
        origin: KeyOrigin,
    ) -> Result<(), Error> {
        keep_all(&self.shared, keys, account, origin)
    }
}

/// Keeps each of `keys`, with `origin`, and tells subscribers. Keys kept
/// before one fails stay kept.
fn keep_all(
    shared: &Shared,
    keys: Vec<KeyMaterial>,
    account: Option<AccountId>,
    origin: KeyOrigin,
) -> Result<(), Error> {
    let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    if let Some(account) = account
        && keys.iter().any(|key| key.secret.is_some())
        && shared.lock()?.account(account)?.is_none()
    {
        return Err(Error::AccountNotFound(account));
    }
    let mut changed = false;
    let result = keys.into_iter().try_for_each(|key| {
        keep_key(shared, key, account, origin)?;
        changed = true;
        Ok(())
    });
    if changed {
        announce_keys(&shared.lock()?)?;
    }
    result
}

/// The key `held` as it is now that its self-signatures changed (`revised`):
/// stored under the same id with the same account, origin, verdict and
/// protection, and the signatures carried over into the secret store, where
/// a protected key stays protected. A key that is unlocked stays so, with the
/// revised secret part.
fn keep_revised(shared: &Shared, held: &HeldKey, revised: KeyMaterial) -> Result<(), Error> {
    let Some(unprotected) = revised.secret.clone() else {
        return Err(CryptoError::Failed("the revised key has no secret part".into()).into());
    };
    let slot = SecretSlot::PrivateKey(held.info.id);
    let before = shared.secrets.get(slot)?;
    let stored = if held.info.protected {
        let sealed = before
            .as_deref()
            .ok_or_else(|| CryptoError::Unusable("the key has no secret part".into()))?;
        shared.crypto.update_secret(sealed, &revised.public)?
    } else {
        unprotected.clone()
    };
    let (mut new, _) = new_key(revised, held.info.account, held.info.origin);
    new.protected = held.info.protected;
    replace_with_secret(shared, held.info.id, new, &stored, before)?;
    if held.info.protected {
        shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .insert(held.info.id, unprotected);
    }
    announce_keys(&shared.lock()?)
}

/// What to store to keep `held` as it is.
fn held_as_new(held: &HeldKey) -> NewKey {
    let KeyInfo {
        scheme,
        fingerprint,
        addresses,
        names,
        secret,
        account,
        created,
        expires,
        origin,
        protected,
        pending,
        revoked,
        ..
    } = held.info.clone();
    NewKey {
        scheme,
        fingerprint,
        addresses,
        names,
        secret,
        account,
        created,
        expires,
        origin,
        protected,
        pending,
        revoked,
        public: held.public.clone(),
    }
}

/// Stores `new` in place of the key `id` and `stored` as its secret part;
/// when the key cannot be stored the secret part is put back as it was
/// (`before`).
fn replace_with_secret(
    shared: &Shared,
    id: KeyId,
    new: NewKey,
    stored: &str,
    before: Option<String>,
) -> Result<(), Error> {
    let slot = SecretSlot::PrivateKey(id);
    shared.secrets.set(slot, stored)?;
    let replaced = match shared.lock() {
        Ok(mut storage) => storage.replace_key(id, new).map_err(Error::from),
        Err(error) => Err(error),
    };
    finish_key_write(shared, slot, before, replaced, Error::KeyNotFound(id))
}

enum KeyWrite<T, E> {
    Commit,
    Restore(T, E),
    Remove(E),
}

// Retain the original error, even if compensating the keychain also fails.
fn key_write<T, K, E>(
    before: Option<T>,
    result: Result<Option<K>, E>,
    missing: E,
) -> KeyWrite<T, E> {
    let failure = match result {
        Ok(Some(_)) => return KeyWrite::Commit,
        Ok(None) => missing,
        Err(error) => error,
    };
    match before {
        Some(old) => KeyWrite::Restore(old, failure),
        None => KeyWrite::Remove(failure),
    }
}

fn finish_key_write<K>(
    shared: &Shared,
    slot: SecretSlot,
    before: Option<String>,
    result: Result<Option<K>, Error>,
    missing: Error,
) -> Result<(), Error> {
    match key_write(before, result, missing) {
        KeyWrite::Commit => Ok(()),
        KeyWrite::Restore(old, error) => {
            restore_secret(shared, slot, &old);
            Err(error)
        }
        KeyWrite::Remove(error) => {
            forget_secret(shared, slot);
            Err(error)
        }
    }
}

/// One decimal digit, uniformly: bytes of 250 and above are discarded so
/// that no digit is likelier than another.
fn random_digit() -> Result<char, Error> {
    loop {
        let mut byte = [0u8; 1];
        getrandom::fill(&mut byte)
            .map_err(|error| CryptoError::Failed(format!("no random numbers: {error}")))?;
        let [value] = byte;
        if value < 250 {
            let digit = u32::from(value % 10);
            return char::from_digit(digit, 10)
                .ok_or_else(|| CryptoError::Failed("a digit out of range".into()).into());
        }
    }
}

pub(super) fn announce_keys(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::KeysChanged(storage.keys()?));
    Ok(())
}

pub(super) fn keep_key(
    shared: &Shared,
    material: KeyMaterial,
    account: Option<AccountId>,
    origin: KeyOrigin,
) -> Result<(), Error> {
    if material.scheme == CryptoScheme::Smime
        && material.secret.is_none()
        && let Some(binding) = shared.crypto.certificate_binding(&material.public)?
    {
        let pending = shared
            .lock()?
            .key_by_fingerprint(CryptoScheme::Smime, &binding)?
            .filter(|key| key.info.pending);
        if let Some(pending) = pending {
            return attach_certificate(shared, &pending, material);
        }
    }
    let (new, secret) = new_key(material, account, origin);
    store_key(shared, new, secret)
}

/// Gives an S/MIME key pair that awaited its certificate the certificate the
/// authority issued: the pair keeps its id, account, origin and secret.
fn attach_certificate(
    shared: &Shared,
    pending: &HeldKey,
    material: KeyMaterial,
) -> Result<(), Error> {
    let (mut new, _) = new_key(material, pending.info.account, pending.info.origin);
    new.secret = true;
    new.account = pending.info.account;
    new.protected = pending.info.protected;
    shared
        .lock()?
        .replace_key(pending.info.id, new)?
        .ok_or(Error::KeyNotFound(pending.info.id))?;
    Ok(())
}

/// Keeps a key. One the person imported or generated is verified from the
/// start: they chose it. One the engine learned by itself is not.
fn store_key(shared: &Shared, new: NewKey, secret: Option<String>) -> Result<(), Error> {
    let chosen = matches!(new.origin, KeyOrigin::Imported | KeyOrigin::Generated)
        .then(|| (new.scheme, new.fingerprint.clone()));
    put_key_and_secret(shared, new, secret)?;
    if let Some((scheme, fingerprint)) = chosen {
        let now = shared.clock.now();
        let mut storage = shared.lock()?;
        if let Some(held) = storage.key_by_fingerprint(scheme, &fingerprint)?
            && !held.info.verification.is_verified()
        {
            storage.set_key_verified(held.info.id, Some(now))?;
        }
    }
    Ok(())
}

fn put_key_and_secret(shared: &Shared, new: NewKey, secret: Option<String>) -> Result<(), Error> {
    let mut storage = shared.lock()?;
    let previous = storage.key_by_fingerprint(new.scheme, &new.fingerprint)?;
    if let Some(previous) = &previous
        && previous.info.secret
    {
        if secret.is_none() {
            return Ok(());
        }
        if previous.info.account != new.account {
            return Err(CryptoError::Unusable(
                "the private key is already assigned to a different account".into(),
            )
            .into());
        }
    }
    if let (Some(previous), Some(secret)) = (&previous, &secret) {
        let slot = SecretSlot::PrivateKey(previous.info.id);
        drop(storage);
        let before = shared.secrets.get(slot)?;
        shared.secrets.set(slot, secret)?;
        let stored = shared
            .lock()
            .and_then(|mut storage| storage.put_key(new).map(Some).map_err(Error::from));
        finish_key_write(
            shared,
            slot,
            before,
            stored,
            Error::KeyNotFound(previous.info.id),
        )?;
        shared
            .unlocked
            .lock()
            .map_err(|_| Error::Poisoned)?
            .remove(&previous.info.id);
        return Ok(());
    }
    let held = storage.put_key(new)?;
    drop(storage);
    if let Some(secret) = secret
        && let Err(error) = shared
            .secrets
            .set(SecretSlot::PrivateKey(held.info.id), &secret)
    {
        if let Err(error) = shared.lock()?.delete_key(held.info.id) {
            log::warn!("cannot roll back key {}: {error}", held.info.id);
        }
        return Err(error.into());
    }
    Ok(())
}

fn new_key(
    material: KeyMaterial,
    account: Option<AccountId>,
    origin: KeyOrigin,
) -> (NewKey, Option<String>) {
    let KeyMaterial {
        scheme,
        fingerprint,
        addresses,
        names,
        created,
        expires,
        revoked,
        public,
        secret,
    } = material;
    (
        NewKey {
            scheme,
            fingerprint,
            addresses,
            names,
            secret: secret.is_some(),
            account: account.filter(|_| secret.is_some()),
            created,
            expires,
            origin,
            protected: false,
            pending: false,
            revoked,
            public,
        },
        secret,
    )
}

pub(super) fn forget_secret(shared: &Shared, slot: SecretSlot) {
    if let Err(error) = shared.secrets.delete(slot) {
        log::warn!("cannot delete {slot:?}: {error}");
    }
}

pub(super) fn restore_secret(shared: &Shared, slot: SecretSlot, secret: &str) {
    if let Err(error) = shared.secrets.set(slot, secret) {
        log::warn!("cannot restore {slot:?}: {error}");
    }
}

/// Builds the wire message or a draft copy, adding Autocrypt and applying requested protection.
pub(super) fn render_outgoing(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    protection: Option<Protection>,
    with_bcc: bool,
) -> Result<Vec<u8>, Error> {
    let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let from = &outgoing.from.address;
    let now = shared.clock.now();
    let pgp = shared
        .lock()?
        .keys_for_address(from, Some(CryptoScheme::OpenPgp))?;
    let prefer_encrypt = shared.lock()?.autocrypt_prefer_encrypt(account)?;
    let autocrypt = own_key(&pgp, account, now)
        .map(|key| {
            shared
                .crypto
                .autocrypt_header(from, &key.public, prefer_encrypt)
        })
        .transpose();
    // A key may be signing-only, in which case it cannot advertise Autocrypt.
    let autocrypt = match autocrypt {
        Ok(value) => value,
        Err(CryptoError::Unusable(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let protected = protection
        .filter(|option| option.sign || option.encrypt)
        .map(|option| protect(shared, account, outgoing, option, pgp, now))
        .transpose()?;
    Ok(compose::render_protected(
        outgoing,
        with_bcc,
        autocrypt.as_deref().or(outgoing.autocrypt.as_deref()),
        protected,
    ))
}

fn protect(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    option: Protection,
    pgp: Vec<HeldKey>,
    now: i64,
) -> Result<compose::Protected, Error> {
    let scheme = option.scheme;
    let from = &outgoing.from.address;
    let storage = shared.lock()?;
    let sender_keys = if scheme == CryptoScheme::OpenPgp {
        pgp
    } else {
        storage.keys_for_address(from, Some(scheme))?
    };
    let sender = own_key(&sender_keys, account, now).ok_or_else(|| missing_key(from))?;
    let mut recipients: Vec<(String, Vec<u8>)> = Vec::new();
    let mut gossip: Vec<(String, Vec<u8>)> = Vec::new();
    let mut others = 0_usize;
    if option.encrypt {
        let mut unique = HashSet::new();
        unique.insert(sender.info.id);
        for address in compose::envelope(outgoing).recipients {
            if address.eq_ignore_ascii_case(from) {
                continue;
            }
            let key = recipient_key(&*storage, account, &address, scheme, now)?
                .ok_or_else(|| missing_key(&address))?;
            others += 1;
            if scheme == CryptoScheme::OpenPgp
                && outgoing
                    .to
                    .iter()
                    .chain(&outgoing.cc)
                    .any(|person| person.address.eq_ignore_ascii_case(&address))
            {
                gossip.push((address.clone(), key.public.clone()));
            }
            if unique.insert(key.info.id) {
                recipients.push((address, key.public));
            }
        }
    }
    drop(storage);
    if scheme == CryptoScheme::Smime {
        refuse_revoked(shared, account, &recipients)?;
    }
    let sign = if option.sign {
        let secret = require_secret(shared, &sender.info)?;
        Some(StoredKey {
            public: sender.public.clone(),
            secret: Some(secret),
        })
    } else {
        None
    };
    let mut encrypt_to: Vec<&[u8]> = recipients
        .iter()
        .map(|(_, public)| public.as_slice())
        .collect();
    if option.encrypt && (!option.sign || encrypt_to.is_empty()) {
        encrypt_to.push(&sender.public);
    }
    // The text is all that inline OpenPGP protects; an invitation has no
    // place in it.
    if option.inline && outgoing.calendar.is_some() {
        return Err(CryptoError::Unsupported(
            "an invitation cannot be protected as inline OpenPGP: use PGP/MIME".into(),
        )
        .into());
    }
    // A text signature covers the text as written: wrapping would change it.
    let text = if option.inline {
        compose::TextFormat::Verbatim
    } else {
        compose::TextFormat::Flowed
    };
    // Inline OpenPGP protects the text itself: it has no entity of its own
    // to carry the headers (RFC 9788), which stay outside as they are.
    let mut entity = if option.inline {
        compose::inner_entity(outgoing, text)
    } else {
        compose::protected_entity(outgoing, text, option.encrypt)
    };
    // Autocrypt-Gossip (section 2.3): the keys of the visible recipients,
    // for each of them to write to the others. Inline PGP has no header
    // block to put them in.
    if option.encrypt && !option.inline && scheme == CryptoScheme::OpenPgp && others > 1 {
        entity = autocrypt::with_gossip(entity, &autocrypt::gossip_headers(shared, &gossip)?);
    }
    let entity = shared.crypto.protect(&Protect {
        scheme,
        entity: &entity,
        sign: sign.as_ref(),
        encrypt_to: &encrypt_to,
        inline: option.inline,
    })?;
    let entity = if option.inline && !outgoing.files.is_empty() {
        inline_files(
            shared,
            outgoing,
            option,
            sign.as_ref(),
            &encrypt_to,
            &entity,
        )?
    } else {
        entity
    };
    Ok(compose::Protected {
        entity,
        hides_subject: option.encrypt && !option.inline,
    })
}

/// The files of an inline OpenPGP message, each protected on its own, as
/// the parts that follow the protected text: an encrypted message carries
/// each as `<name>.pgp`, an only signed one as it is, with the detached
/// signature `<name>.sig` after it.
fn inline_files(
    shared: &Shared,
    outgoing: &Outgoing<'_>,
    option: Protection,
    sign: Option<&StoredKey>,
    encrypt_to: &[&[u8]],
    body: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let protected = outgoing
        .files
        .iter()
        .map(|file| {
            shared.crypto.protect_file(&ProtectFile {
                scheme: option.scheme,
                data: file.data,
                sign,
                encrypt_to,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut parts = Vec::with_capacity(protected.len().saturating_mul(2));
    for (file, bytes) in outgoing.files.iter().zip(&protected) {
        let name = if file.name.trim().is_empty() {
            "attachment"
        } else {
            file.name.as_str()
        };
        if option.encrypt {
            parts.push(compose::File {
                name: format!("{name}.pgp"),
                mime_type: "application/octet-stream".to_owned(),
                content_id: None,
                data: bytes,
            });
        } else {
            parts.push(compose::File {
                name: file.name.clone(),
                mime_type: file.mime_type.clone(),
                content_id: None,
                data: file.data,
            });
            parts.push(compose::File {
                name: format!("{name}.sig"),
                mime_type: "application/pgp-signature".to_owned(),
                content_id: None,
                data: bytes,
            });
        }
    }
    Ok(compose::inline_message(body, &parts))
}

/// Mail is not encrypted to a certificate its issuer revoked. A certificate
/// whose revocation cannot be asked is used: the person is not locked out of
/// writing by a responder that is down.
fn refuse_revoked(
    shared: &Shared,
    account: AccountId,
    recipients: &[(String, Vec<u8>)],
) -> Result<(), Error> {
    let lookup = Lookup {
        shared,
        account: Some(account),
    };
    for (address, public) in recipients {
        match shared.crypto.certificate_revocation(public, &lookup)? {
            Revocation::Good => {}
            Revocation::Revoked(why) => {
                return Err(
                    CryptoError::Unusable(format!("the certificate for {address} {why}")).into(),
                );
            }
            Revocation::Unknown(why) => {
                log::info!("cannot tell whether the certificate for {address} is revoked: {why}");
            }
        }
    }
    Ok(())
}

fn missing_key(address: &str) -> CryptoError {
    CryptoError::Unusable(format!("no suitable key is available for {address}"))
}

/// The unprotected secret part of a key: from the secret store, or for a key
/// protected by a passphrase from those unlocked; `None` when it is locked
/// or not kept.
pub(crate) fn secret_of(shared: &Shared, info: &KeyInfo) -> Result<Option<String>, Error> {
    if info.protected {
        let unlocked = shared.unlocked.lock().map_err(|_| Error::Poisoned)?;
        return Ok(unlocked.get(&info.id).cloned());
    }
    Ok(shared.secrets.get(SecretSlot::PrivateKey(info.id))?)
}

/// [`secret_of`] for a caller that needs the secret part: when it is not
/// there, the error says whether unlocking the key would help.
fn require_secret(shared: &Shared, info: &KeyInfo) -> Result<String, Error> {
    if let Some(secret) = secret_of(shared, info)? {
        return Ok(secret);
    }
    Err(if info.protected {
        CryptoError::PassphraseRequired
    } else {
        CryptoError::Unusable("the key has no secret part".into())
    }
    .into())
}

fn has_expired(key: &KeyInfo, now: i64) -> bool {
    key.expires.is_some_and(|expires| expires <= now)
}

fn expired_key(address: &str) -> CryptoError {
    CryptoError::Unusable(format!(
        "the key held for {address} has expired, so mail cannot be encrypted to it"
    ))
}

fn active(key: &KeyInfo, now: i64) -> bool {
    !key.revoked && key.created <= now && key.expires.is_none_or(|expires| expires > now)
}

fn revoked_key(address: &str) -> CryptoError {
    CryptoError::Unusable(format!(
        "the key held for {address} was revoked, so mail cannot be encrypted to it"
    ))
}

fn own_key(keys: &[HeldKey], account: AccountId, now: i64) -> Option<&HeldKey> {
    keys.iter()
        .filter(|key| {
            key.info.secret
                && !key.info.pending
                && key.info.account.is_none_or(|owner| owner == account)
        })
        .filter(|key| active(&key.info, now))
        .max_by_key(|key| (key.info.account.is_some(), key.info.created, key.info.id))
}

fn recipient_key(
    storage: &dyn Storage,
    account: AccountId,
    address: &str,
    scheme: CryptoScheme,
    now: i64,
) -> Result<Option<HeldKey>, Error> {
    let held: Vec<HeldKey> = storage
        .keys_for_address(address, Some(scheme))?
        .into_iter()
        .filter(|key| key.info.origin != KeyOrigin::Autocrypt && !key.info.pending)
        .collect();
    let expired = held.iter().any(|key| has_expired(&key.info, now));
    let revoked = held.iter().any(|key| key.info.revoked);
    let imported = held
        .into_iter()
        .filter(|key| active(&key.info, now))
        .max_by_key(|key| {
            (
                key.info.origin != KeyOrigin::Signature,
                key.info.created,
                key.info.id,
            )
        });
    if imported.is_some() || scheme != CryptoScheme::OpenPgp {
        return match imported {
            None if revoked => Err(revoked_key(address).into()),
            None if expired => Err(expired_key(address).into()),
            imported => Ok(imported),
        };
    }
    let Some(peer) = storage.autocrypt_peer(account, address)? else {
        return Ok(None);
    };
    // The key the peer's own header gave, however old: the recommendation
    // discourages a stale one, and the person may still choose it. A key
    // only a third party's gossip gave comes second.
    let mut expired = false;
    let mut revoked = false;
    for id in [peer.key, peer.gossip_key].into_iter().flatten() {
        match storage.key(id)? {
            Some(key) if active(&key.info, now) => return Ok(Some(key)),
            Some(key) if key.info.revoked => revoked = true,
            Some(key) if has_expired(&key.info, now) => expired = true,
            _ => {}
        }
    }
    if revoked {
        Err(revoked_key(address).into())
    } else if expired {
        Err(expired_key(address).into())
    } else {
        Ok(None)
    }
}

/// Learns the sender's Autocrypt state from an already downloaded header block.
pub(crate) fn received_headers(
    shared: &Shared,
    account: AccountId,
    raw: &[u8],
) -> Result<(), Error> {
    let headers = parse::security_headers(raw);
    if let Some(sender) = headers.sender {
        learn_peer(
            shared,
            account,
            &sender,
            headers.date,
            headers.autocrypt.as_deref(),
        )?;
    }
    Ok(())
}

pub(super) fn received_body(
    shared: &Arc<Shared>,
    account: AccountId,
    raw: &[u8],
    mut body: MessageBody,
) -> Result<MessageBody, Error> {
    let headers = parse::security_headers(raw);
    let sender = headers.sender.as_deref();
    if let Some(sender) = sender {
        learn_peer(
            shared,
            account,
            sender,
            headers.date,
            headers.autocrypt.as_deref(),
        )?;
    }
    if !headers.protected && !parse::inline_openpgp(&body) {
        return Ok(body);
    }
    // A provider's confirmation request is signed with a key the engine
    // may not hold yet: look for it before the signature is judged.
    let waiting = match sender {
        Some(sender) => wks::awaiting(shared, account, sender),
        None => Ok(Vec::new()),
    }
    .unwrap_or_else(|error| {
        log::warn!("cannot look for key publications that await a confirmation: {error}");
        Vec::new()
    });
    if let Some(first) = waiting.first()
        && let Err(error) = wks::provider_key(shared, account, &first.submission)
    {
        log::info!("no key of the provider of a key publication: {error}");
    }
    let Some(opened) = open(shared, account, raw, sender)? else {
        return Ok(body);
    };
    if let (Some(entity), Some(sender)) = (&opened.entity, sender)
        && !waiting.is_empty()
        && let Err(error) = wks::answer(shared, account, sender, &waiting, entity, &opened.security)
    {
        log::warn!("cannot answer a key publication's confirmation request: {error}");
    }
    if let Some(key) = opened.learned {
        let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        let mut storage = shared.lock()?;
        if storage
            .key_by_fingerprint(key.scheme, &key.fingerprint)?
            .is_none()
        {
            storage.put_key(new_key(key, None, KeyOrigin::Signature).0)?;
            announce_keys(&storage)?;
        }
    }
    if let Some(entity) = &opened.entity
        && opened.security.decrypted
        && !opened
            .security
            .signature
            .as_ref()
            .is_some_and(|signature| signature.status == SignatureStatus::Invalid)
    {
        autocrypt::learn_gossip(shared, account, raw, entity, headers.date)?;
    }
    let protected = opened
        .entity
        .as_deref()
        .and_then(|entity| parse::protected_headers(entity, sender, &opened.security));
    if let Some(entity) = opened.entity {
        let content = parse::body(body.id, &entity);
        body.text = content.text;
        body.html = content.html;
        body.attachments = content.attachments;
        for file in &mut body.attachments {
            file.part.0.insert_str(0, PROTECTED_PART);
        }
    } else {
        body.text = None;
        body.html = None;
        body.attachments.clear();
    }
    if let Some(protected) = protected {
        adopt_protected(shared, &mut body, protected)?;
    }
    body.security = Some(opened.security);
    Ok(body)
}

/// Puts the headers a payload protected (RFC 9788) in place of the outer
/// ones, which a relay may have changed: the body names them, replaces its
/// `Cc` and `Reply-To`, and the subject of an encrypted message, which
/// outside only says it is hidden, becomes the one the listing shows.
///
/// A signed message whose inner `From` is not the outer one's has no
/// inner headers to adopt (see [`parse::protected_headers`]).
fn adopt_protected(
    shared: &Shared,
    body: &mut MessageBody,
    protected: ProtectedHeaders,
) -> Result<(), Error> {
    if !protected.from_mismatch || protected.encrypted {
        body.cc.clone_from(&protected.cc);
        body.reply_to.clone_from(&protected.reply_to);
    }
    if protected.encrypted
        && let Some(subject) = &protected.subject
    {
        let mut storage = shared.lock()?;
        if let Some(summary) = storage.set_message_subject(body.id, subject)? {
            storage.publish(Event::MessagesUpserted(vec![summary]));
        }
    }
    body.protected_headers = Some(Box::new(protected));
    Ok(())
}

pub(super) fn received_part(
    shared: &Shared,
    account: AccountId,
    id: MessageId,
    raw: &[u8],
    section: &str,
) -> Result<Vec<u8>, Error> {
    let sender = parse::security_headers(raw).sender;
    open(shared, account, raw, sender.as_deref())?
        .and_then(|opened| opened.entity)
        .and_then(|entity| parse::part(&entity, &PartId(section.to_owned())))
        .ok_or(Error::MessageGone(id))
}

fn open(
    shared: &Shared,
    account: AccountId,
    raw: &[u8],
    sender: Option<&str>,
) -> Result<Option<Unprotected>, Error> {
    let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let lookup = Lookup {
        shared,
        account: Some(account),
    };
    Ok(shared.crypto.unprotect(raw, sender, &lookup)?)
}

fn learn_peer(
    shared: &Shared,
    account: AccountId,
    sender: &str,
    date: Option<i64>,
    header: Option<&str>,
) -> Result<(), Error> {
    let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let now = shared.clock.now();
    let date = date.unwrap_or_default().min(now);
    let storage = shared.lock()?;
    let existing = storage.autocrypt_peer(account, sender)?;
    if header.is_none() && existing.is_none() {
        return Ok(());
    }
    let row = storage
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    if row.address.as_str().eq_ignore_ascii_case(sender) {
        return Ok(());
    }
    drop(storage);
    let mut peer = existing.unwrap_or_else(|| AutocryptPeer {
        account,
        address: sender.to_lowercase(),
        key: None,
        last_seen: date,
        autocrypt_timestamp: i64::MIN,
        prefer_encrypt: false,
        gossip_key: None,
        gossip_timestamp: 0,
    });
    let old = (peer.last_seen, peer.autocrypt_timestamp, peer.key);
    peer.last_seen = peer.last_seen.max(date);
    let learned = header
        .filter(|_| peer.key.is_none() || date > peer.autocrypt_timestamp)
        .and_then(|value| shared.crypto.autocrypt_parse(value).ok())
        .filter(|header| header.address.eq_ignore_ascii_case(sender));
    let mut storage = shared.lock()?;
    let mut added = false;
    if let Some(header) = learned {
        let key = match storage.key_by_fingerprint(header.key.scheme, &header.key.fingerprint)? {
            Some(held) => held,
            None => {
                added = true;
                storage.put_key(new_key(header.key, None, KeyOrigin::Autocrypt).0)?
            }
        };
        peer.key = Some(key.info.id);
        peer.autocrypt_timestamp = date;
        peer.prefer_encrypt = header.prefer_encrypt;
    }
    if old != (peer.last_seen, peer.autocrypt_timestamp, peer.key) {
        storage.put_autocrypt_peer(&peer)?;
    }
    if added {
        announce_keys(&storage)?;
    }
    Ok(())
}

/// What the crypto library may ask the engine while it works: keys, the
/// person's S/MIME trust and, for what a certificate points to, the host's
/// fetcher.
pub(super) struct Lookup<'a> {
    shared: &'a Shared,
    /// Whose keys `own` answers; without one, those that belong to no account.
    account: Option<AccountId>,
}

impl<'a> Lookup<'a> {
    /// A lookup for work that belongs to no account.
    pub(super) fn unscoped(shared: &'a Shared) -> Self {
        Self {
            shared,
            account: None,
        }
    }
}

impl KeyLookup for Lookup<'_> {
    fn own(&self, scheme: CryptoScheme) -> Result<Vec<StoredKey>, CryptoError> {
        let storage = self.shared.lock().map_err(lookup_error)?;
        let own = storage
            .keys()
            .map_err(lookup_error)?
            .into_iter()
            .filter(|key| {
                key.scheme == scheme
                    && key.secret
                    && !key.pending
                    && key.account.is_none_or(|owner| Some(owner) == self.account)
            })
            .map(|key| storage.key(key.id).map_err(lookup_error))
            .collect::<Result<Vec<_>, _>>()?;
        drop(storage);
        let mut keys = Vec::new();
        for held in own.into_iter().flatten() {
            if let Some(secret) = secret_of(self.shared, &held.info).map_err(lookup_error)? {
                keys.push(StoredKey {
                    public: held.public,
                    secret: Some(secret),
                });
            }
        }
        Ok(keys)
    }

    fn find(
        &self,
        scheme: CryptoScheme,
        query: KeyQuery<'_>,
    ) -> Result<Vec<StoredKey>, CryptoError> {
        let storage = self.shared.lock().map_err(lookup_error)?;
        let held: Vec<HeldKey> = match query {
            KeyQuery::Address(address) => storage
                .keys_for_address(address, Some(scheme))
                .map_err(lookup_error)?
                .into_iter()
                .filter(|key| !key.info.pending)
                .collect(),
            KeyQuery::Fingerprint(fingerprint) => storage
                .key_by_fingerprint(scheme, fingerprint)
                .map_err(lookup_error)?
                .into_iter()
                .filter(|key| !key.info.pending)
                .collect(),
        };
        Ok(held
            .into_iter()
            .map(|key| StoredKey {
                public: key.public,
                secret: None,
            })
            .collect())
    }

    fn verified(&self, scheme: CryptoScheme, fingerprint: &str) -> Result<bool, CryptoError> {
        Ok(self
            .shared
            .lock()
            .map_err(lookup_error)?
            .key_by_fingerprint(scheme, fingerprint)
            .map_err(lookup_error)?
            .is_some_and(|key| key.info.verification.is_verified()))
    }

    fn trust(&self) -> Result<CertificateTrust, CryptoError> {
        let stored = self
            .shared
            .lock()
            .map_err(lookup_error)?
            .smime_trust()
            .map_err(lookup_error)?;
        Ok(CertificateTrust {
            authorities: stored
                .authorities
                .into_iter()
                .map(|authority| authority.der)
                .collect(),
            certificates: stored.certificates,
        })
    }

    fn fetch(&self, request: Fetch<'_>) -> Result<Vec<u8>, CryptoError> {
        let fetcher = &self.shared.certificates;
        match request {
            Fetch::Issuer { url } | Fetch::Crl { url } => fetcher.get(url),
            Fetch::Ocsp { url, request } => fetcher.post(url, "application/ocsp-request", request),
        }
        .map_err(lookup_error)
    }
}

fn lookup_error(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Lookup(error.to_string())
}

mod discovery;

#[cfg(test)]
mod tests;
