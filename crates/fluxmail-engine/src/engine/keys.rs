//! Key storage and MIME protection for OpenPGP, Autocrypt and S/MIME.

use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, Bytes, CryptoScheme, Event, KeyGeneration, KeyId, KeyImport, KeyInfo, KeyOrigin,
    MessageBody, MessageId, PartId, Protection, SecretKeyExport, SecretKeyFormat,
};

use super::Engine;
use crate::compose::{self, Outgoing};
use crate::parse;
use crate::shared::{Locked, Shared};
use crate::{
    AutocryptPeer, CertificateTrust, CryptoError, Error, Fetch, Generate, HeldKey, KeyLookup,
    KeyMaterial, KeyQuery, NewKey, Protect, Revocation, SecretSlot, Storage, StoredKey,
    Unprotected,
};

const AUTOCRYPT_FRESHNESS: i64 = 35 * 24 * 60 * 60;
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
        let shared = &self.shared;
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

fn store_key(shared: &Shared, new: NewKey, secret: Option<String>) -> Result<(), Error> {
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
        let stored = shared.lock()?.put_key(new);
        if let Err(error) = stored {
            if let Some(before) = before {
                restore_secret(shared, slot, &before);
            } else {
                forget_secret(shared, slot);
            }
            return Err(error.into());
        }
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
    let autocrypt = own_key(&pgp, account, now)
        .map(|key| shared.crypto.autocrypt_header(from, &key.public, false))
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
) -> Result<Vec<u8>, Error> {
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
    if option.encrypt {
        let mut unique = HashSet::new();
        unique.insert(sender.info.id);
        for address in compose::envelope(outgoing).recipients {
            if address.eq_ignore_ascii_case(from) {
                continue;
            }
            let key = recipient_key(&*storage, account, &address, scheme, now)?
                .ok_or_else(|| missing_key(&address))?;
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
    // A text signature covers the text as written: wrapping would change it.
    let text = if option.inline {
        compose::TextFormat::Verbatim
    } else {
        compose::TextFormat::Flowed
    };
    let entity = compose::inner_entity(outgoing, text);
    Ok(shared.crypto.protect(&Protect {
        scheme,
        entity: &entity,
        sign: sign.as_ref(),
        encrypt_to: &encrypt_to,
        inline: option.inline,
    })?)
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
                return Err(CryptoError::Unusable(format!(
                    "the certificate for {address} {why}"
                ))
                .into());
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

fn active(key: &KeyInfo, now: i64) -> bool {
    key.created <= now && key.expires.is_none_or(|expires| expires > now)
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
    let imported = storage
        .keys_for_address(address, Some(scheme))?
        .into_iter()
        .filter(|key| {
            key.info.origin != KeyOrigin::Autocrypt && !key.info.pending && active(&key.info, now)
        })
        .max_by_key(|key| {
            (
                key.info.origin != KeyOrigin::Signature,
                key.info.created,
                key.info.id,
            )
        });
    if imported.is_some() || scheme != CryptoScheme::OpenPgp {
        return Ok(imported);
    }
    let Some(peer) = storage.autocrypt_peer(account, address)? else {
        return Ok(None);
    };
    let Some(id) = peer
        .key
        .filter(|_| peer.last_seen.saturating_sub(peer.autocrypt_timestamp) <= AUTOCRYPT_FRESHNESS)
    else {
        return Ok(None);
    };
    Ok(storage.key(id)?.filter(|key| active(&key.info, now)))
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
    shared: &Shared,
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
    if !headers.protected && !parse::inline_openpgp(body.text.as_deref()) {
        return Ok(body);
    }
    let Some(opened) = open(shared, account, raw, sender)? else {
        return Ok(body);
    };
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
    body.security = Some(opened.security);
    Ok(body)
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
                .filter(|key| key.info.origin != KeyOrigin::Autocrypt && !key.info.pending)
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

#[cfg(test)]
mod tests;
