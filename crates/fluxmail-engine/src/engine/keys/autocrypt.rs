//! Autocrypt Level 1 beyond the `Autocrypt` header: the encryption
//! recommendation (section 3), gossip (section 2.3) and the Setup Message
//! (section 4). <https://autocrypt.org/level1.html>

use fluxmail_proto::{
    AccountId, AttachmentContent, Bytes, ComposeId, Correspondent, CryptoScheme, Draft,
    DraftHeader, EmailAddress, EncryptionRecommendation, KeyId, KeyOrigin, MessageId,
    NewAttachment,
};

use super::{
    active, announce_keys, keys_for, new_key, own_key, own_key_for, peer_for, preference,
    renew_key, require_secret, serves, stands_for_address, vouched_for,
};
use crate::engine::Engine;
use crate::shared::Shared;
use crate::{Abandon, AutocryptPeer, CryptoError, Error, HeldKey, parse};

/// A key whose latest `Autocrypt` header is older than this, measured from
/// the newest message seen from the peer, may be out of date.
pub(super) const AUTOCRYPT_FRESHNESS: i64 = 35 * 24 * 60 * 60;

/// The `Content-Type` of the Setup Message's attachment.
pub(super) const SETUP_TYPE: &str = "application/autocrypt-setup";

/// The header field that marks a Setup Message (section 4.3).
const SETUP_HEADER: &str = "Autocrypt-Setup-Message";

const SETUP_BEGIN: &str = "-----BEGIN PGP MESSAGE-----";
const SETUP_END: &str = "-----END PGP MESSAGE-----";

impl Engine {
    /// Autocrypt's recommendation for a message from `account` to
    /// `recipients`: the weakest of the recipients' (any without a usable
    /// key disables encryption), raised to [`EncryptionRecommendation::Encrypt`]
    /// when it answers an encrypted message and every key is current.
    /// Without recipients, or without a key of the account's own, encryption
    /// is disabled.
    pub(in crate::engine) fn encryption_recommendation(
        &self,
        account: AccountId,
        recipients: &[EmailAddress],
        reply_to: Option<MessageId>,
    ) -> Result<EncryptionRecommendation, Error> {
        let encrypted_reply = match reply_to {
            Some(id) => self
                .message_body(id)?
                .security
                .is_some_and(|security| security.encrypted),
            None => false,
        };
        let now = self.shared.clock.now();
        let storage = self.shared.lock()?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let own = keys_for(&*storage, row.address.as_str(), None)?;
        let mutual = storage.autocrypt_prefer_encrypt(account)?;
        // Whether a recipient's certificate is trusted may ask the network,
        // so neither the storage nor the key changes are locked for it.
        drop(storage);
        if own_key_for(&self.shared, &own, account, now, |usage| usage.encrypt)?.is_none() {
            return Ok(EncryptionRecommendation::Disable);
        }
        let mut states = Vec::with_capacity(recipients.len());
        for recipient in recipients {
            states.push(recommend(
                &self.shared,
                account,
                recipient.as_str(),
                mutual,
                now,
            )?);
        }
        Ok(combine(&states, encrypted_reply))
    }

    /// Sends the account's OpenPGP secret key, encrypted with `setup_code`,
    /// to the account's own address as an Autocrypt Setup Message.
    pub(in crate::engine) fn send_autocrypt_setup_message(
        &self,
        account: AccountId,
        setup_code: &str,
    ) -> Result<(), Error> {
        let (address, secret, prefer_encrypt) = {
            let _serial = self
                .shared
                .key_changes
                .lock()
                .map_err(|_| Error::Poisoned)?;
            let now = self.shared.clock.now();
            let storage = self.shared.lock()?;
            let row = storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            let keys = keys_for(&*storage, row.address.as_str(), Some(CryptoScheme::OpenPgp))?;
            let prefer_encrypt = storage.autocrypt_prefer_encrypt(account)?;
            drop(storage);
            let key = own_key(&keys, account, now).ok_or_else(|| {
                CryptoError::Unusable(format!(
                    "{} has no OpenPGP key to put in a Setup Message",
                    row.address.as_str()
                ))
            })?;
            (
                row.address.as_str().to_owned(),
                require_secret(&self.shared, &key.info)?,
                prefer_encrypt,
            )
        };
        let message =
            self.shared
                .crypto
                .autocrypt_setup_seal(&secret, prefer_encrypt, setup_code)?;
        self.send_with_engine_header(
            setup_draft(account, &address, &message),
            DraftHeader {
                name: SETUP_HEADER.to_owned(),
                value: "v1".to_owned(),
            },
        )
    }

    /// Opens the Setup Message `message` with `setup_code` and keeps the
    /// secret key it carries for the account the message belongs to, with
    /// the encryption preference it was sent with.
    pub(in crate::engine) fn import_autocrypt_setup_message(
        &self,
        message: MessageId,
        setup_code: &str,
    ) -> Result<(), Error> {
        let account = self
            .shared
            .lock()?
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?
            .account;
        let body = self.message_body(message)?;
        let file = body
            .attachments
            .iter()
            .find(|file| file.mime_type.eq_ignore_ascii_case(SETUP_TYPE))
            .ok_or_else(|| {
                CryptoError::Malformed("the message is not an Autocrypt Setup Message".into())
            })?;
        let data = self.attachment(message, file.part.clone(), None, &Abandon::default())?;
        let text = String::from_utf8_lossy(&data.0);
        let armored = armored_message(&text).ok_or_else(|| {
            CryptoError::Malformed("the Setup Message holds no OpenPGP message".into())
        })?;
        let setup = self
            .shared
            .crypto
            .autocrypt_setup_open(armored, setup_code)?;
        let keys = self.shared.crypto.import(setup.secret.as_bytes(), None)?;
        if keys.is_empty() || keys.iter().any(|key| key.secret.is_none()) {
            return Err(
                CryptoError::Malformed("the Setup Message holds no secret key".into()).into(),
            );
        }
        self.keep_keys(keys, Some(account), KeyOrigin::Imported)?;
        self.shared
            .lock()?
            .set_autocrypt_prefer_encrypt(account, setup.prefer_encrypt)?;
        Ok(())
    }
}

/// The recommendation for one recipient (section 3.2).
///
/// A key the person imported, or a certificate mail may be encrypted to, is
/// as good as one the recipient advertises, but not better: only Autocrypt
/// headers say the recipient wants mutual encryption. A key that came with an `Autocrypt`
/// header is current while no more than [`AUTOCRYPT_FRESHNESS`] separates
/// its header from the newest message seen from the peer; a key only a third
/// party's gossip gave is never more than a discouraged one. When the header
/// gives another key than the verified one mail goes to, encryption is not
/// turned on for that; but as anybody can write such a header, it does not
/// speak against encrypting to the verified key either, which would send the
/// answer to encrypted mail in the clear.
fn recommend(
    shared: &Shared,
    account: AccountId,
    address: &str,
    own_mutual: bool,
    now: i64,
) -> Result<EncryptionRecommendation, Error> {
    let held = keys_for(&*shared.lock()?, address, None)?;
    let mut chosen = false;
    // The verified OpenPGP key mail goes to, when there is one.
    let mut verified: Option<&HeldKey> = None;
    for key in &held {
        let compared =
            key.info.scheme == CryptoScheme::OpenPgp && key.info.verification.is_verified();
        if (!chosen || compared)
            && stands_for_address(&key.info)
            && !key.info.pending
            && active(&key.info, now)
            && serves(shared, key, |usage| usage.encrypt)?
            && vouched_for(shared, account, key, address)?
        {
            chosen = true;
            if compared
                && verified.is_none_or(|best| preference(&best.info) < preference(&key.info))
            {
                verified = Some(key);
            }
        }
    }
    let storage = shared.lock()?;
    let usable = |id: Option<KeyId>| -> Result<bool, Error> {
        Ok(match id {
            Some(id) => storage
                .key(id)?
                .is_some_and(|key| !key.info.pending && active(&key.info, now)),
            None => false,
        })
    };
    let peer = peer_for(&*storage, account, address)?;
    if let Some(peer) = &peer
        && usable(peer.key)?
    {
        // The peer may have replaced the key: mail still goes to the old one.
        if verified.is_some_and(|key| peer.key != Some(key.info.id)) {
            return Ok(EncryptionRecommendation::Available);
        }
        let current =
            peer.last_seen.saturating_sub(peer.autocrypt_timestamp) <= AUTOCRYPT_FRESHNESS;
        return Ok(if current {
            if own_mutual && peer.prefer_encrypt {
                EncryptionRecommendation::Encrypt
            } else {
                EncryptionRecommendation::Available
            }
        } else if chosen {
            EncryptionRecommendation::Available
        } else {
            EncryptionRecommendation::Discourage
        });
    }
    if chosen {
        return Ok(EncryptionRecommendation::Available);
    }
    if let Some(peer) = &peer
        && usable(peer.gossip_key)?
    {
        return Ok(EncryptionRecommendation::Discourage);
    }
    Ok(EncryptionRecommendation::Disable)
}

/// The recommendation for a message to every one of `states` (section 3.3).
fn combine(states: &[EncryptionRecommendation], encrypted_reply: bool) -> EncryptionRecommendation {
    use EncryptionRecommendation::{Available, Disable, Discourage, Encrypt};
    if states.is_empty() || states.contains(&Disable) {
        Disable
    } else if states.contains(&Discourage) {
        Discourage
    } else if encrypted_reply || states.iter().all(|state| *state == Encrypt) {
        Encrypt
    } else {
        Available
    }
}

/// The `Autocrypt-Gossip` header fields (name, colon and folded value, each
/// ended by a line break) for the keys of `recipients`, each as
/// `(address, public key)`. A key that cannot be advertised (it cannot
/// encrypt) is left out.
pub(super) fn gossip_headers(
    shared: &Shared,
    recipients: &[(String, Vec<u8>)],
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    for (address, public) in recipients {
        match shared.crypto.autocrypt_header(address, public, false) {
            Ok(value) => {
                let value = crate::compose::wire_autocrypt(value, address);
                out.extend_from_slice(b"Autocrypt-Gossip: ");
                out.extend_from_slice(value.trim().as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            Err(CryptoError::Unusable(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(out)
}

/// The MIME `entity` with `gossip` (from [`gossip_headers`]) in front of its
/// own header fields.
pub(super) fn with_gossip(entity: Vec<u8>, gossip: &[u8]) -> Vec<u8> {
    if gossip.is_empty() {
        return entity;
    }
    let mut out = Vec::with_capacity(gossip.len() + entity.len());
    out.extend_from_slice(gossip);
    out.extend_from_slice(&entity);
    out
}

/// Learns what the encrypted payload `entity` of a received message says of
/// its other recipients (section 2.3): a gossip header counts only for an
/// address the message itself (`raw`) was sent to, and only when it is newer
/// than what the account already learned from gossip for that address.
pub(super) fn learn_gossip(
    shared: &Shared,
    account: AccountId,
    raw: &[u8],
    entity: &[u8],
    date: Option<i64>,
) -> Result<(), Error> {
    let values = parse::gossip::headers(entity);
    if values.is_empty() {
        return Ok(());
    }
    let recipients = parse::gossip::recipients(raw);
    let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
    let date = date.unwrap_or_default().min(shared.clock.now());
    let own = shared
        .lock()?
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?
        .address;
    let mut changed = false;
    for value in values {
        let Ok(header) = shared.crypto.autocrypt_parse(&value) else {
            continue;
        };
        let address = header.address.to_lowercase();
        if address.eq_ignore_ascii_case(own.as_str()) || !recipients.contains(&address) {
            continue;
        }
        let mut storage = shared.lock()?;
        let existing = peer_for(&*storage, account, &address)?;
        if existing
            .as_ref()
            .is_some_and(|peer| peer.gossip_key.is_some() && peer.gossip_timestamp >= date)
        {
            continue;
        }
        let key = match storage.key_by_fingerprint(header.key.scheme, &header.key.fingerprint)? {
            Some(held) => {
                changed |= renew_key(shared, &mut *storage, &held, &header.key)?;
                held
            }
            None => {
                changed = true;
                storage.put_key(new_key(header.key, None, KeyOrigin::Autocrypt).0)?
            }
        };
        let mut peer = existing.unwrap_or(AutocryptPeer {
            account,
            address,
            key: None,
            last_seen: 0,
            autocrypt_timestamp: i64::MIN,
            prefer_encrypt: false,
            gossip_key: None,
            gossip_timestamp: 0,
        });
        peer.gossip_key = Some(key.info.id);
        peer.gossip_timestamp = date;
        storage.put_autocrypt_peer(&peer)?;
    }
    if changed {
        announce_keys(&shared.lock()?)?;
    }
    Ok(())
}

/// The message that carries a Setup Message (section 4.3): to the account's
/// own `address`, `multipart/mixed` with a short explanation and the
/// `application/autocrypt-setup` attachment, marked by the
/// `Autocrypt-Setup-Message` header.
fn setup_draft(account: AccountId, address: &str, message: &str) -> Draft {
    let file = format!(
        "<html><body>\r\n\
         <p>This is the Autocrypt Setup File used to transfer settings from one email program to another.</p>\r\n\
         <p>For more information, please see https://autocrypt.org/file-format</p>\r\n\
         <pre>\r\n{message}\r\n</pre>\r\n\
         </body></html>\r\n"
    );
    Draft {
        compose: ComposeId(0),
        account,
        identity: None,
        expected_sender: None,
        expected_mailbox: None,
        to: vec![Correspondent {
            name: None,
            address: address.to_owned(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Autocrypt Setup Message".to_owned(),
        text: Some(
            "This message contains all information to transfer your Autocrypt settings \
             along with your secret key securely from your original email program.\r\n\r\n\
             To set up your new email program for Autocrypt, please follow the instructions \
             that should be presented by your new program. If your new program asks for \
             the Setup Code, enter the one that your original program showed you when it \
             created this message."
                .to_owned(),
        ),
        html: None,
        attachments: vec![NewAttachment {
            name: "autocrypt-setup-message.html".to_owned(),
            mime_type: SETUP_TYPE.to_owned(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(file.into_bytes())),
        }],
        reply_of: None,
        forward_of: None,
        invitation: None,
        deliver_by: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
    }
}

/// The armored OpenPGP message in the text of a Setup Message's attachment,
/// which is an HTML page around it (or the armor alone).
fn armored_message(text: &str) -> Option<&str> {
    let start = text.find(SETUP_BEGIN)?;
    let tail = text.get(start..)?;
    let end = tail.find(SETUP_END)?.checked_add(SETUP_END.len())?;
    tail.get(..end)
}

#[cfg(test)]
mod tests;
