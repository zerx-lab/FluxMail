//! Key storage and MIME protection for OpenPGP, Autocrypt and S/MIME.

use std::cmp::Reverse;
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
    AutocryptPeer, CertificateTrust, CertificateUsage, CryptoError, Error, Fetch, Generate,
    HeldKey, KeyLookup, KeyMaterial, KeyQuery, NewKey, Protect, ProtectFile, Revocation, Revoke,
    SecretSlot, Storage, StorageError, StoredKey, Unprotected,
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

    /// Keeps the decoded key of a backup. Unlike one the person hands over
    /// ([`import_key`](Self::import_key)) it does not count as verified for
    /// coming in: the backup says whether it was. The verdict on a key that
    /// is here already stays.
    pub(super) fn restore_key(
        &self,
        keys: Vec<KeyMaterial>,
        account: Option<AccountId>,
    ) -> Result<(), Error> {
        keep_each(&self.shared, keys, account, KeyOrigin::Imported, false)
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
        store_key(&self.shared, new, secret, true)?;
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
    keep_each(shared, keys, account, origin, is_chosen(origin))
}

/// [`keep_all`], where `verified` says whether the keys count as verified by
/// being kept.
fn keep_each(
    shared: &Shared,
    keys: Vec<KeyMaterial>,
    account: Option<AccountId>,
    origin: KeyOrigin,
    verified: bool,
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
        place_key(shared, key, account, origin, verified)?;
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
        update_unlocked(shared, held.info.id, unprotected)?;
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
    place_key(shared, material, account, origin, is_chosen(origin))
}

/// Whether the person chose a key of this origin, which verifies it. One the
/// engine learned by itself is not verified.
fn is_chosen(origin: KeyOrigin) -> bool {
    matches!(origin, KeyOrigin::Imported | KeyOrigin::Generated)
}

fn place_key(
    shared: &Shared,
    material: KeyMaterial,
    account: Option<AccountId>,
    origin: KeyOrigin,
    verified: bool,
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
    // Storing a public copy leaves a key of the person's own as it is: what
    // the copy adds goes into both of its parts first.
    if material.scheme == CryptoScheme::OpenPgp && material.secret.is_none() {
        let own = shared
            .lock()?
            .key_by_fingerprint(material.scheme, &material.fingerprint)?
            .filter(|key| key.info.secret);
        if let Some(own) = own {
            renew_own(shared, &own, &material)?;
        }
    }
    let (new, secret) = new_key(with_held(shared, material)?, account, origin);
    store_key(shared, new, secret, verified)
}

/// Adds to a key of the person's own what `received`, a public copy of it,
/// says that it does not: a revocation made elsewhere, a later expiry. The
/// secret part takes the same signatures, and keeps its protection.
fn renew_own(shared: &Shared, held: &HeldKey, received: &KeyMaterial) -> Result<(), Error> {
    let renewed = shared.crypto.renew(&held.public, &received.public)?;
    if renewed.public == held.public {
        return Ok(());
    }
    let slot = SecretSlot::PrivateKey(held.info.id);
    let stored = shared.secrets.get(slot)?;
    let next = stored
        .as_deref()
        .map(|stored| shared.crypto.update_secret(stored, &renewed.public))
        .transpose()?;
    // A key that is unlocked stays so, with the signatures added.
    let open = shared
        .unlocked
        .lock()
        .map_err(|_| Error::Poisoned)?
        .get(&held.info.id)
        .map(|open| shared.crypto.update_secret(open, &renewed.public))
        .transpose()?;
    let (mut new, _) = new_key(renewed, None, held.info.origin);
    new.secret = true;
    new.account = held.info.account;
    new.protected = held.info.protected;
    match next {
        Some(next) => replace_with_secret(shared, held.info.id, new, &next, stored)?,
        // What the copy says of the key is kept all the same, and the other
        // keys beside it are not held up.
        None => {
            log::warn!(
                "key {} has no secret part in the secret store: only its public part is updated",
                held.info.id
            );
            shared
                .lock()?
                .replace_key(held.info.id, new)?
                .ok_or(Error::KeyNotFound(held.info.id))?;
        }
    }
    if let Some(open) = open {
        update_unlocked(shared, held.info.id, open)?;
    }
    Ok(())
}

/// Puts the revised secret part of an unlocked key in place of the one held
/// in memory. A key that was locked meanwhile stays locked.
fn update_unlocked(shared: &Shared, id: KeyId, secret: String) -> Result<(), Error> {
    if let Some(open) = shared
        .unlocked
        .lock()
        .map_err(|_| Error::Poisoned)?
        .get_mut(&id)
    {
        *open = secret;
    }
    Ok(())
}

/// `material` with what the held copy of the same OpenPGP key says that it
/// does not: a copy from before a revocation must not undo it.
fn with_held(shared: &Shared, material: KeyMaterial) -> Result<KeyMaterial, Error> {
    if material.scheme != CryptoScheme::OpenPgp {
        return Ok(material);
    }
    let held = shared
        .lock()?
        .key_by_fingerprint(material.scheme, &material.fingerprint)?;
    let Some(held) = held.filter(|held| held.public != material.public) else {
        return Ok(material);
    };
    let mut merged = shared.crypto.renew(&material.public, &held.public)?;
    if merged.public == material.public {
        return Ok(material);
    }
    merged.secret = material
        .secret
        .as_deref()
        .map(|secret| shared.crypto.update_secret(secret, &merged.public))
        .transpose()?;
    Ok(merged)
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

/// Keeps a key, and with `verified` records that the person vouches for it.
/// Without, a key that is new is unverified and one held keeps its verdict.
fn store_key(
    shared: &Shared,
    new: NewKey,
    secret: Option<String>,
    verified: bool,
) -> Result<(), Error> {
    let chosen = verified.then(|| (new.scheme, new.fingerprint.clone()));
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

/// One text of an outgoing message, and who gets it.
pub(super) struct OutgoingCopy {
    pub(super) recipients: Vec<String>,
    pub(super) raw: Vec<u8>,
}

/// An outgoing message as it is delivered.
pub(super) struct Copies {
    /// What the visible recipients get and the sender keeps. It goes to
    /// nobody when every recipient has a copy of their own.
    pub(super) main: OutgoingCopy,
    /// The copies of recipients the others must not learn of, each to be
    /// delivered on its own.
    pub(super) hidden: Vec<OutgoingCopy>,
}

/// Builds the text a draft is stored as, adding Autocrypt and applying
/// requested protection. It keeps its `Bcc` field.
pub(super) fn render_draft(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    protection: Option<Protection>,
    resolve: &compose::ResolveFiles<'_>,
) -> Result<Vec<u8>, Error> {
    let prepared = prepare(shared, account, outgoing, protection, resolve)?;
    let (mut encrypt_to, mut hidden_to) = prepared.recipients();
    // A draft reaches no recipient who could learn of another.
    if prepared.names_recipients() {
        encrypt_to.append(&mut hidden_to);
    }
    prepared.render(
        shared,
        outgoing,
        &encrypt_to,
        &hidden_to,
        true,
        &mut compose::Reuse::default(),
    )
}

/// Builds the wire message as the texts to deliver. It is one, unless it is
/// encrypted with S/MIME and has `Bcc` recipients: S/MIME names every
/// certificate a message is encrypted to, so each of them gets a copy
/// encrypted to them alone.
pub(super) fn render_copies(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    protection: Option<Protection>,
    resolve: &compose::ResolveFiles<'_>,
    reuse: &mut compose::Reuse,
) -> Result<Copies, Error> {
    let prepared = prepare(shared, account, outgoing, protection, resolve)?;
    let mut recipients = compose::envelope(outgoing).recipients;
    let mut hidden = Vec::new();
    let (encrypt_to, mut hidden_to) = prepared.recipients();
    if prepared.names_recipients() {
        hidden_to.clear();
        for (address, public) in prepared.keys.iter().flat_map(|keys| &keys.hidden) {
            recipients.retain(|known| known != address);
            hidden.push(OutgoingCopy {
                recipients: vec![address.clone()],
                raw: prepared.render(
                    shared,
                    outgoing,
                    &[public],
                    &[],
                    false,
                    &mut compose::Reuse::default(),
                )?,
            });
        }
    }
    Ok(Copies {
        main: OutgoingCopy {
            recipients,
            raw: prepared.render(shared, outgoing, &encrypt_to, &hidden_to, false, reuse)?,
        },
        hidden,
    })
}

/// What an outgoing message needs beside its own content.
struct Prepared<'a> {
    resolve: &'a compose::ResolveFiles<'a>,
    autocrypt: Option<String>,
    /// `None` when the message is not protected.
    keys: Option<ChosenKeys>,
}

/// The keys that protect an outgoing message.
struct ChosenKeys {
    option: Protection,
    sign: Option<StoredKey>,
    /// The sender's own key to encrypt to, so the sent copy stays readable;
    /// `None` when the message is not encrypted.
    own: Option<Vec<u8>>,
    /// The keys of the `To` and `Cc` recipients, each once.
    visible: Vec<(String, Vec<u8>)>,
    /// The keys of the `Bcc` recipients that no visible one shares.
    hidden: Vec<(String, Vec<u8>)>,
    /// Serialize once, even when S/MIME needs a separate envelope per Bcc.
    entity: Vec<u8>,
}

/// The sender's keys for a message to protect.
struct SenderKeys {
    option: Protection,
    /// The key that signs, or why its secret part is not to be had.
    sign: Option<Result<StoredKey, Error>>,
    /// The key to encrypt to for the sender's own copy.
    reader: Option<HeldKey>,
}

impl Prepared<'_> {
    /// Encryption that shows each recipient who the others are.
    fn names_recipients(&self) -> bool {
        self.keys
            .as_ref()
            .is_some_and(|keys| keys.option.scheme == CryptoScheme::Smime)
    }

    /// The keys to encrypt to: those that may be named, and those that may not.
    fn recipients(&self) -> (Vec<&[u8]>, Vec<&[u8]>) {
        let Some(keys) = &self.keys else {
            return (Vec::new(), Vec::new());
        };
        (
            keys.visible
                .iter()
                .map(|(_, public)| public.as_slice())
                .chain(keys.own.as_deref())
                .collect(),
            keys.hidden
                .iter()
                .map(|(_, public)| public.as_slice())
                .collect(),
        )
    }

    fn render(
        &self,
        shared: &Shared,
        outgoing: &Outgoing<'_>,
        encrypt_to: &[&[u8]],
        hidden_to: &[&[u8]],
        with_bcc: bool,
        reuse: &mut compose::Reuse,
    ) -> Result<Vec<u8>, Error> {
        let autocrypt = self.autocrypt.as_deref().or(outgoing.autocrypt.as_deref());
        let Some(keys) = &self.keys else {
            return compose::render_staged(outgoing, with_bcc, autocrypt, self.resolve, reuse);
        };
        let protected = protect(shared, outgoing, keys, encrypt_to, hidden_to, self.resolve)?;
        Ok(compose::render_protected(
            outgoing,
            with_bcc,
            autocrypt,
            Some(protected),
        ))
    }
}

/// The ways `address` may be spelled where a key or a peer is held, lowercase:
/// mail names an international domain in ASCII, a person in its own script.
fn spellings(address: &str) -> Vec<String> {
    let wire = compose::wire_address(address).to_lowercase();
    let shown = compose::shown_address(&wire).to_lowercase();
    let mut all = vec![wire];
    for other in [shown, address.to_lowercase()] {
        if !all.contains(&other) {
            all.push(other);
        }
    }
    all
}

/// The keys held for `address`, however it is spelled.
fn keys_for(
    storage: &dyn Storage,
    address: &str,
    scheme: Option<CryptoScheme>,
) -> Result<Vec<HeldKey>, StorageError> {
    let mut found: Vec<HeldKey> = Vec::new();
    for spelling in spellings(address) {
        for key in storage.keys_for_address(&spelling, scheme)? {
            if !found.iter().any(|held| held.info.id == key.info.id) {
                found.push(key);
            }
        }
    }
    Ok(found)
}

/// What `account` learned of the Autocrypt of `address`, however it is
/// spelled: the state with the newest header.
fn peer_for(
    storage: &dyn Storage,
    account: AccountId,
    address: &str,
) -> Result<Option<AutocryptPeer>, StorageError> {
    let mut newest: Option<AutocryptPeer> = None;
    for spelling in spellings(address) {
        if let Some(peer) = storage.autocrypt_peer(account, &spelling)?
            && newest
                .as_ref()
                .is_none_or(|known| known.autocrypt_timestamp < peer.autocrypt_timestamp)
        {
            newest = Some(peer);
        }
    }
    Ok(newest)
}

fn prepare<'a>(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    protection: Option<Protection>,
    resolve: &'a compose::ResolveFiles<'a>,
) -> Result<Prepared<'a>, Error> {
    let from = &outgoing.from.address;
    let now = shared.clock.now();
    // The rows and the secret store have to agree.
    let serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let pgp = keys_for(&*shared.lock()?, from, Some(CryptoScheme::OpenPgp))?;
    let prefer_encrypt = shared.lock()?.autocrypt_prefer_encrypt(account)?;
    let autocrypt = own_key(&pgp, account, now)
        .map(|key| {
            shared
                .crypto
                .autocrypt_header(from, &key.public, prefer_encrypt)
                .map(|value| compose::wire_autocrypt(value, from))
        })
        .transpose();
    // A key may be signing-only, in which case it cannot advertise Autocrypt.
    let autocrypt = match autocrypt {
        Ok(value) => value,
        Err(CryptoError::Unusable(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let sender = protection
        .filter(|option| option.sign || option.encrypt)
        .map(|option| sender_keys(shared, account, from, option, pgp, now))
        .transpose()?;
    // The recipients' certificates may take the network to check, and
    // opening other mail must not wait for that.
    drop(serial);
    let keys = sender
        .map(|sender| choose_keys(shared, account, outgoing, sender, now, resolve))
        .transpose()?;
    Ok(Prepared {
        autocrypt,
        keys,
        resolve,
    })
}

/// The keys of `from` that `option` needs. Call it with
/// [`Shared::key_changes`] locked.
fn sender_keys(
    shared: &Shared,
    account: AccountId,
    from: &str,
    option: Protection,
    pgp: Vec<HeldKey>,
    now: i64,
) -> Result<SenderKeys, Error> {
    let scheme = option.scheme;
    let held = if scheme == CryptoScheme::OpenPgp {
        pgp
    } else {
        keys_for(&*shared.lock()?, from, Some(scheme))?
    };
    // The two are one key, or for S/MIME often two certificates.
    let own = |purpose: Purpose| {
        own_key_for(shared, &held, account, now, purpose)?
            .ok_or_else(|| Error::from(missing_key(from)))
    };
    let signer = option.sign.then(|| own(|usage| usage.sign)).transpose()?;
    let reader = option
        .encrypt
        .then(|| own(|usage| usage.encrypt))
        .transpose()?;
    Ok(SenderKeys {
        option,
        sign: signer.map(|signer| {
            Ok::<_, Error>(StoredKey {
                public: signer.public.clone(),
                secret: Some(require_secret(shared, &signer.info)?),
            })
        }),
        reader: reader.cloned(),
    })
}

/// Adds the recipients' keys to the sender's. May ask the network about
/// their certificates: not to be called with the storage or
/// [`Shared::key_changes`] locked.
fn choose_keys(
    shared: &Shared,
    account: AccountId,
    outgoing: &Outgoing<'_>,
    sender: SenderKeys,
    now: i64,
    resolve: &compose::ResolveFiles<'_>,
) -> Result<ChosenKeys, Error> {
    let SenderKeys {
        option,
        sign,
        reader,
    } = sender;
    let scheme = option.scheme;
    let from = &outgoing.from.address;
    let mut visible: Vec<(String, Vec<u8>)> = Vec::new();
    let mut hidden: Vec<(String, Vec<u8>)> = Vec::new();
    let mut gossip: Vec<(String, Vec<u8>)> = Vec::new();
    let mut others = 0_usize;
    if let Some(reader) = &reader {
        let mut named = HashSet::from([reader.info.id]);
        // The visible recipients come first, so that a key one of them
        // shares with a hidden one is known to be named already.
        for address in compose::envelope(outgoing).recipients {
            if compose::same_address(&address, from) {
                continue;
            }
            let key = recipient_key(shared, account, &address, scheme, now)?
                .ok_or_else(|| missing_key(&address))?;
            others += 1;
            let shown = outgoing
                .to
                .iter()
                .chain(&outgoing.cc)
                .any(|person| compose::bare(&person.address).eq_ignore_ascii_case(&address));
            if !shown {
                if !named.contains(&key.info.id) {
                    hidden.push((address, key.public));
                }
                continue;
            }
            if scheme == CryptoScheme::OpenPgp {
                gossip.push((address.clone(), key.public.clone()));
            }
            if named.insert(key.info.id) {
                visible.push((address, key.public));
            }
        }
    }
    let sign = sign.transpose()?;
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
        compose::protected_entity(outgoing, text, option.encrypt, resolve)?
    };
    // Autocrypt-Gossip (section 2.3): the keys of the visible recipients,
    // for each of them to write to the others. Inline PGP has no header
    // block to put them in.
    if option.encrypt && !option.inline && option.scheme == CryptoScheme::OpenPgp && others > 1 {
        entity = autocrypt::with_gossip(entity, &autocrypt::gossip_headers(shared, &gossip)?);
    }
    Ok(ChosenKeys {
        option,
        sign,
        own: reader.map(|reader| reader.public),
        visible,
        hidden,
        entity,
    })
}

fn protect(
    shared: &Shared,
    outgoing: &Outgoing<'_>,
    keys: &ChosenKeys,
    encrypt_to: &[&[u8]],
    hidden_to: &[&[u8]],
    resolve: &compose::ResolveFiles<'_>,
) -> Result<compose::Protected, Error> {
    let option = keys.option;
    let entity = shared.crypto.protect(&Protect {
        scheme: option.scheme,
        entity: &keys.entity,
        sign: keys.sign.as_ref(),
        encrypt_to,
        hidden_to,
        inline: option.inline,
    })?;
    let entity = if option.inline && !outgoing.files.is_empty() {
        inline_files(
            shared, outgoing, keys, encrypt_to, hidden_to, entity, resolve,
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
    keys: &ChosenKeys,
    encrypt_to: &[&[u8]],
    hidden_to: &[&[u8]],
    body: Vec<u8>,
    resolve: &compose::ResolveFiles<'_>,
) -> Result<Vec<u8>, Error> {
    let mut parts = compose::InlineMessage::new(body);
    for (index, file) in outgoing.files.iter().enumerate() {
        let resolved = resolve(index)?;
        let data = resolved.as_deref().unwrap_or(file.data);
        let bytes = shared.crypto.protect_file(&ProtectFile {
            scheme: keys.option.scheme,
            data,
            sign: keys.sign.as_ref(),
            encrypt_to,
            hidden_to,
        })?;
        let name = if file.name.trim().is_empty() {
            "attachment"
        } else {
            file.name.as_str()
        };
        if keys.option.encrypt {
            parts.push(&compose::File {
                name: format!("{name}.pgp"),
                mime_type: "application/octet-stream".to_owned(),
                content_id: None,
                data: &bytes,
            });
        } else {
            parts.push(&compose::File {
                name: file.name.clone(),
                mime_type: file.mime_type.clone(),
                content_id: None,
                data,
            });
            parts.push(&compose::File {
                name: format!("{name}.sig"),
                mime_type: "application/pgp-signature".to_owned(),
                content_id: None,
                data: &bytes,
            });
        }
    }
    Ok(parts.finish())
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

fn untrusted_certificate(address: &str) -> CryptoError {
    CryptoError::Unusable(format!(
        "the certificate held for {address} only came with a signature and nothing vouches for \
         it, so mail cannot be encrypted to it: trust it for the address first"
    ))
}

/// What a certificate must be good for.
type Purpose = fn(CertificateUsage) -> bool;

/// Whether `key` serves `purpose`. An OpenPGP key has subkeys for each; a
/// certificate may do only one, and a key pair that awaits its certificate
/// does nothing yet.
fn serves(shared: &Shared, key: &HeldKey, purpose: Purpose) -> Result<bool, Error> {
    Ok(match key.info.scheme {
        CryptoScheme::OpenPgp => true,
        CryptoScheme::Smime => {
            !key.info.pending && purpose(shared.crypto.certificate_usage(&key.public)?)
        }
    })
}

/// Whether mail for `address` may be encrypted to `key`. Anyone can sign a
/// message with a certificate that names any address, so one that came with
/// a signature must be trusted, or verified by the person. May ask the
/// network for an issuer: not to be called with the storage or
/// [`Shared::key_changes`] locked.
fn vouched_for(
    shared: &Shared,
    account: AccountId,
    key: &HeldKey,
    address: &str,
) -> Result<bool, Error> {
    if key.info.scheme != CryptoScheme::Smime
        || key.info.origin != KeyOrigin::Signature
        || key.info.verification.is_verified()
    {
        return Ok(true);
    }
    let lookup = Lookup {
        shared,
        account: Some(account),
    };
    // A certificate names its address in one spelling.
    for spelling in spellings(address) {
        if shared
            .crypto
            .certificate_trusted(&key.public, &spelling, &lookup)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// [`own_key`] among those that serve `purpose`.
fn own_key_for<'a>(
    shared: &Shared,
    keys: &'a [HeldKey],
    account: AccountId,
    now: i64,
    purpose: Purpose,
) -> Result<Option<&'a HeldKey>, Error> {
    let mut serving = Vec::with_capacity(keys.len());
    for key in keys {
        if serves(shared, key, purpose)? {
            serving.push(key);
        }
    }
    Ok(own_key(serving, account, now))
}

fn own_key<'a>(
    keys: impl IntoIterator<Item = &'a HeldKey>,
    account: AccountId,
    now: i64,
) -> Option<&'a HeldKey> {
    keys.into_iter()
        .filter(|key| {
            key.info.secret
                && !key.info.pending
                && key.info.account.is_none_or(|owner| owner == account)
        })
        .filter(|key| active(&key.info, now))
        .max_by_key(|key| (key.info.account.is_some(), key.info.created, key.info.id))
}

/// Whether a held key is one for its addresses on its own. One that only an
/// `Autocrypt` header gave counts through the peer's state, which the next
/// header replaces, until the person verifies it.
fn stands_for_address(key: &KeyInfo) -> bool {
    key.origin != KeyOrigin::Autocrypt || key.verification.is_verified()
}

/// How a key to encrypt to ranks among those of its address, the highest
/// first: one the person vouches for comes before any newer one found since.
fn preference(key: &KeyInfo) -> (bool, bool, i64, KeyId) {
    (
        key.verification.is_verified(),
        key.origin != KeyOrigin::Signature,
        key.created,
        key.id,
    )
}

/// The key to encrypt mail for `address` to. Mail is not encrypted to a
/// certificate its issuer revoked: the next one serves. A certificate whose
/// revocation cannot be asked is used: the person is not locked out of
/// writing by a responder that is down. Asks the network about certificates:
/// not to be called with the storage or [`Shared::key_changes`] locked.
fn recipient_key(
    shared: &Shared,
    account: AccountId,
    address: &str,
    scheme: CryptoScheme,
    now: i64,
) -> Result<Option<HeldKey>, Error> {
    let held: Vec<HeldKey> = keys_for(&*shared.lock()?, address, Some(scheme))?
        .into_iter()
        .filter(|key| stands_for_address(&key.info) && !key.info.pending)
        .collect();
    let expired = held.iter().any(|key| has_expired(&key.info, now));
    let revoked = held.iter().any(|key| key.info.revoked);
    let mut usable = Vec::with_capacity(held.len());
    for key in held {
        if active(&key.info, now) && serves(shared, &key, |usage| usage.encrypt)? {
            usable.push(key);
        }
    }
    usable.sort_by_key(|key| Reverse(preference(&key.info)));
    let untrusted = !usable.is_empty();
    let lookup = Lookup {
        shared,
        account: Some(account),
    };
    let mut withdrawn = None;
    for key in usable {
        if !vouched_for(shared, account, &key, address)? {
            continue;
        }
        if scheme == CryptoScheme::Smime {
            // The log names no recipient: they may be in `Bcc`.
            match shared.crypto.certificate_revocation(&key.public, &lookup)? {
                Revocation::Good => {}
                Revocation::Revoked(why) => {
                    withdrawn.get_or_insert(why);
                    continue;
                }
                Revocation::Unknown(why) => {
                    log::info!("cannot tell whether a recipient's certificate is revoked: {why}");
                }
            }
        }
        return Ok(Some(key));
    }
    if let Some(why) = withdrawn {
        return Err(CryptoError::Unusable(format!("the certificate for {address} {why}")).into());
    }
    if scheme != CryptoScheme::OpenPgp {
        return if untrusted {
            Err(untrusted_certificate(address).into())
        } else if revoked {
            Err(revoked_key(address).into())
        } else if expired {
            Err(expired_key(address).into())
        } else {
            Ok(None)
        };
    }
    let storage = shared.lock()?;
    let Some(peer) = peer_for(&*storage, account, address)? else {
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
        body.calendars = content.calendars;
        // The event shown is the one read outside. Of an encrypted message
        // there is none, so its calendar shows as a file.
        if body.invitation.is_none() {
            body.attachments.append(&mut body.calendars);
        }
        for file in body.attachments.iter_mut().chain(&mut body.calendars) {
            file.part.0.insert_str(0, PROTECTED_PART);
        }
    } else {
        body.text = None;
        body.html = None;
        body.attachments.clear();
        body.calendars.clear();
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

/// Opens a message as it is stored, without learning anything from it. May
/// ask the network about a certificate: not to be called with the storage or
/// [`Shared::key_changes`] locked.
pub(super) fn open(
    shared: &Shared,
    account: AccountId,
    raw: &[u8],
    sender: Option<&str>,
) -> Result<Option<Unprotected>, Error> {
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
    let existing = peer_for(&*storage, account, sender)?;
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
    let mut changed = false;
    if let Some(header) = learned {
        let key = match storage.key_by_fingerprint(header.key.scheme, &header.key.fingerprint)? {
            Some(held) => {
                changed = renew_key(shared, &mut *storage, &held, &header.key)?;
                held
            }
            None => {
                changed = true;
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
    if changed {
        announce_keys(&storage)?;
    }
    Ok(())
}

/// Adds to a correspondent's key what `received`, a copy of it that came with
/// a message, says that it does not: a later expiry, a new subkey, a
/// revocation. Answers whether there was anything. The key keeps its id,
/// origin and verdict. The person's own keys change only by their hand.
fn renew_key(
    shared: &Shared,
    storage: &mut dyn Storage,
    held: &HeldKey,
    received: &KeyMaterial,
) -> Result<bool, Error> {
    if held.info.secret || held.public == received.public {
        return Ok(false);
    }
    let renewed = shared.crypto.renew(&held.public, &received.public)?;
    if renewed.public == held.public {
        return Ok(false);
    }
    storage.put_key(new_key(renewed, None, held.info.origin).0)?;
    Ok(true)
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
        // The rows and the secret store have to agree.
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| lookup_error(Error::Poisoned))?;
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
            KeyQuery::Address(address) => {
                let mut held = keys_for(&*storage, address, Some(scheme)).map_err(lookup_error)?;
                held.retain(|key| !key.info.pending);
                held
            }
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
        // Through the account's own proxy, on whichever thread this runs.
        let _scope = self
            .account
            .map(|account| self.shared.network.enter(account));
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
