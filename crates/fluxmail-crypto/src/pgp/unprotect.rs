//! Opening a received OpenPGP message: PGP/MIME `multipart/encrypted` and
//! `multipart/signed` (RFC 3156), and inline PGP in a plain text body.

use std::io::Cursor;

use fluxmail_engine::{CryptoError, KeyLookup, KeyQuery, Unprotected};
use fluxmail_proto::{CryptoScheme, MessageSecurity, Signature, SignatureStatus};
use pgp::composed::{
    CleartextSignedMessage, DecryptionOptions, Deserializable, DetachedSignature, Message,
    SignedPublicKey, SignedSecretKey, TheRing,
};
use pgp::types::{KeyDetails, Password};

use super::keys::{
    self, Verifier, all_fingerprints, parse_public, summarize, usable_at, verifiers,
};
use crate::mime::{self, Entity};

/// A key that may have made a signature, whether the engine holds it for
/// the sender's address, and whether the person vouches for it (only asked
/// of a key held for the sender).
struct Candidate {
    key: SignedPublicKey,
    for_sender: bool,
    verified: bool,
}

/// Who a signature says made it.
#[derive(Debug, Default)]
struct Issuer {
    fingerprints: Vec<String>,
    key_ids: Vec<String>,
}

impl Issuer {
    fn of(signature: &pgp::packet::Signature) -> Self {
        Self {
            fingerprints: signature
                .issuer_fingerprint()
                .into_iter()
                .map(|fingerprint| format!("{fingerprint:X}"))
                .collect(),
            key_ids: signature
                .issuer_key_id()
                .into_iter()
                .map(|id| id.to_string().to_ascii_uppercase())
                .collect(),
        }
    }

    fn names(&self, key: &SignedPublicKey) -> bool {
        let fingerprints = all_fingerprints(key);
        if self
            .fingerprints
            .iter()
            .any(|fingerprint| fingerprints.contains(fingerprint))
        {
            return true;
        }
        let ids: Vec<String> = std::iter::once(
            key.primary_key
                .legacy_key_id()
                .to_string()
                .to_ascii_uppercase(),
        )
        .chain(
            key.public_subkeys
                .iter()
                .map(|subkey| subkey.key.legacy_key_id().to_string().to_ascii_uppercase()),
        )
        .collect();
        self.key_ids.iter().any(|id| ids.contains(id))
    }
}

/// Decides what a signature is worth: the first candidate key that checks it
/// names its signer; a key that is the issuer but does not check it means
/// the message was changed; no candidate being the issuer means no key here
/// can say.
fn judge(
    candidates: &[Candidate],
    issuer: &Issuer,
    now: i64,
    verify: impl Fn(&Verifier<'_>) -> bool,
) -> Signature {
    for candidate in candidates {
        if verifiers(&candidate.key).iter().any(&verify) {
            let summary = summarize(&candidate.key);
            let trusted = candidate.for_sender && usable_at(&candidate.key, now);
            return Signature {
                status: if !trusted {
                    SignatureStatus::Untrusted
                } else if candidate.verified {
                    SignatureStatus::Valid
                } else {
                    SignatureStatus::Unverified
                },
                signer: summary.names.first().cloned(),
                fingerprint: Some(summary.fingerprint),
                note: None,
            };
        }
    }
    let known = candidates
        .iter()
        .find(|candidate| issuer.names(&candidate.key));
    Signature {
        status: if known.is_some() {
            SignatureStatus::Invalid
        } else {
            SignatureStatus::UnknownKey
        },
        signer: known.and_then(|candidate| summarize(&candidate.key).names.into_iter().next()),
        fingerprint: known
            .map(|candidate| summarize(&candidate.key).fingerprint)
            .or_else(|| issuer.fingerprints.first().cloned()),
        note: None,
    }
}

/// The keys that may check a signature: those held for the sender, then
/// those held under the issuer's fingerprints.
fn candidates(
    keys: &dyn KeyLookup,
    sender: Option<&str>,
    issuer: &Issuer,
) -> Result<Vec<Candidate>, CryptoError> {
    let mut found: Vec<Candidate> = Vec::new();
    let mut add = |stored: Vec<fluxmail_engine::StoredKey>,
                   for_sender: bool|
     -> Result<(), CryptoError> {
        for stored in stored {
            match parse_public(&stored.public) {
                Ok(key) => {
                    if !found.iter().any(|known| {
                        known.key.primary_key.fingerprint() == key.primary_key.fingerprint()
                    }) {
                        let verified = !for_sender
                            || keys.verified(CryptoScheme::OpenPgp, &summarize(&key).fingerprint)?;
                        found.push(Candidate {
                            key,
                            for_sender,
                            verified,
                        });
                    }
                }
                Err(error) => log::warn!("a stored OpenPGP key is unreadable: {error}"),
            }
        }
        Ok(())
    };
    if let Some(sender) = sender {
        add(
            keys.find(
                CryptoScheme::OpenPgp,
                KeyQuery::Address(&sender.to_lowercase()),
            )?,
            true,
        )?;
    }
    for fingerprint in &issuer.fingerprints {
        add(
            keys.find(CryptoScheme::OpenPgp, KeyQuery::Fingerprint(fingerprint))?,
            false,
        )?;
    }
    Ok(found)
}

pub(crate) fn unprotect(
    entity: &Entity<'_>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Option<Unprotected>, CryptoError> {
    let content_type = entity.content_type();
    let protocol = content_type.param("protocol").map(str::to_ascii_lowercase);
    match (content_type.essence.as_str(), protocol.as_deref()) {
        ("multipart/encrypted", Some("application/pgp-encrypted")) => {
            let Some(boundary) = content_type.param("boundary") else {
                return Ok(None);
            };
            let parts = mime::multipart_parts(entity.body, boundary);
            let Some(payload) = parts.get(1).map(|raw| Entity::split(raw)) else {
                return Ok(None);
            };
            let data = mime::decode_transfer(
                payload.body,
                payload.header("content-transfer-encoding").as_deref(),
            );
            decrypt(&data, sender, keys, now).map(Some)
        }
        ("multipart/signed", Some("application/pgp-signature")) => {
            let Some(boundary) = content_type.param("boundary") else {
                return Ok(None);
            };
            let parts = mime::multipart_parts(entity.body, boundary);
            let (Some(content), Some(signature)) = (parts.first(), parts.get(1)) else {
                return Ok(None);
            };
            let signature = Entity::split(signature);
            let armored = mime::decode_transfer(
                signature.body,
                signature.header("content-transfer-encoding").as_deref(),
            );
            let signature = verify_detached(content, &armored, sender, keys, now)?;
            Ok(Some(Unprotected {
                security: MessageSecurity {
                    scheme: CryptoScheme::OpenPgp,
                    encrypted: false,
                    decrypted: false,
                    signature: Some(signature),
                },
                entity: Some((*content).to_vec()),
                learned: None,
            }))
        }
        ("text/plain", _) => inline(entity, sender, keys, now),
        _ => Ok(None),
    }
}

/// The own secret keys that parse.
fn own_secrets(keys: &dyn KeyLookup) -> Result<Vec<SignedSecretKey>, CryptoError> {
    let mut secrets = Vec::new();
    for stored in keys.own(CryptoScheme::OpenPgp)? {
        let Some(text) = stored.secret.as_deref() else {
            continue;
        };
        match keys::parse_secret(text) {
            Ok(key) => secrets.push(key),
            Err(error) => log::warn!("a stored OpenPGP secret key is unreadable: {error}"),
        }
    }
    Ok(secrets)
}

fn parse_message(data: &[u8]) -> Result<Message<'static>, CryptoError> {
    let armored = data.trim_ascii_start().starts_with(b"-----BEGIN PGP");
    let cursor = Cursor::new(data.to_vec());
    if armored {
        Message::from_armor(cursor)
            .map(|(message, _)| message)
            .map_err(keys::malformed)
    } else {
        Message::from_bytes(cursor).map_err(keys::malformed)
    }
}

/// Decrypts an OpenPGP message payload and checks the signature inside it.
fn decrypt(
    data: &[u8],
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Unprotected, CryptoError> {
    let message = parse_message(data)?;
    let encrypted = message.is_encrypted();
    let undecryptable = || Unprotected {
        security: MessageSecurity {
            scheme: CryptoScheme::OpenPgp,
            encrypted: true,
            decrypted: false,
            signature: None,
        },
        entity: None,
        learned: None,
    };
    let mut message = if encrypted {
        let secrets = own_secrets(keys)?;
        if secrets.is_empty() {
            return Ok(undecryptable());
        }
        let passwords: Vec<Password> = secrets.iter().map(|_| Password::empty()).collect();
        // GnuPG 2.4 and newer encrypt with its own AEAD packet (OCB) to
        // keys that advertise it; it is authenticated, so accepting it is safe.
        let ring = TheRing {
            secret_keys: secrets.iter().collect(),
            key_passwords: passwords.iter().collect(),
            decrypt_options: DecryptionOptions::new().enable_gnupg_aead(),
            ..Default::default()
        };
        match message.decrypt_the_ring(ring, true) {
            Ok((message, _)) => message,
            Err(error) => {
                log::debug!("no stored OpenPGP key opens the message: {error}");
                return Ok(undecryptable());
            }
        }
    } else {
        message
    };
    for _ in 0..2 {
        if message.is_compressed() || message.is_signed() {
            message = match message.decompress() {
                Ok(message) => message,
                Err(error) => {
                    log::debug!("the OpenPGP message cannot be decompressed: {error}");
                    return Ok(undecryptable());
                }
            };
        }
    }
    let plain = match message.as_data_vec() {
        Ok(plain) => plain,
        Err(error) => {
            log::debug!("the decrypted OpenPGP message is damaged: {error}");
            return Ok(undecryptable());
        }
    };
    let signature = verify_message(&message, sender, keys, now)?;
    Ok(Unprotected {
        security: MessageSecurity {
            scheme: CryptoScheme::OpenPgp,
            encrypted,
            decrypted: encrypted,
            signature,
        },
        entity: Some(plain),
        learned: None,
    })
}

/// The verdict on the signature inside a message that has been read to its
/// end; `None` when the message is not signed.
fn verify_message(
    message: &Message<'_>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Option<Signature>, CryptoError> {
    let Message::Signed { reader, .. } = message else {
        return Ok(None);
    };
    let count = reader.num_signatures();
    let mut verdict: Option<Signature> = None;
    for index in 0..count {
        let Some(signature) = reader.signature(index) else {
            continue;
        };
        let issuer = Issuer::of(signature);
        let candidates = candidates(keys, sender, &issuer)?;
        let current = judge(&candidates, &issuer, now, |verifier| {
            message
                .verify_nested_explicit(index, verifier.key())
                .is_ok()
        });
        // The first signature that verifies decides; failing that, the
        // first verdict stands.
        let verified = matches!(
            current.status,
            SignatureStatus::Valid | SignatureStatus::Unverified | SignatureStatus::Untrusted
        );
        if verdict.is_none() || verified {
            verdict = Some(current);
        }
        if verified {
            break;
        }
    }
    Ok(verdict)
}

/// The verdict on a detached signature over `content`.
fn verify_detached(
    content: &[u8],
    signature: &[u8],
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Signature, CryptoError> {
    let (signature, _) =
        DetachedSignature::from_reader_single(Cursor::new(signature)).map_err(keys::malformed)?;
    let issuer = Issuer::of(&signature.signature);
    let candidates = candidates(keys, sender, &issuer)?;
    // What was received, line endings made canonical; then the same with
    // trailing whitespace dropped, which text-mode signers hash.
    let exact = mime::crlf(content);
    let stripped = mime::canonicalize(content);
    Ok(judge(&candidates, &issuer, now, |verifier| {
        verifier.verifies_detached(&signature, &exact)
            || (stripped != exact && verifier.verifies_detached(&signature, &stripped))
    }))
}

const MESSAGE_BEGIN: &str = "-----BEGIN PGP MESSAGE-----";
const MESSAGE_END: &str = "-----END PGP MESSAGE-----";
const CLEARTEXT_BEGIN: &str = "-----BEGIN PGP SIGNED MESSAGE-----";
const CLEARTEXT_END: &str = "-----END PGP SIGNATURE-----";

/// Inline PGP: an armored message or a cleartext signature somewhere in a
/// plain text body. Best effort: single part bodies only.
fn inline(
    entity: &Entity<'_>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Option<Unprotected>, CryptoError> {
    let body = mime::decode_transfer(
        entity.body,
        entity.header("content-transfer-encoding").as_deref(),
    );
    let text = String::from_utf8_lossy(&body);
    let charset = entity
        .content_type()
        .param("charset")
        .unwrap_or("utf-8")
        .to_owned();
    let wrap = |before: &str, middle: &[u8], after: &str| -> Vec<u8> {
        let mut out = format!(
            "Content-Type: text/plain; charset={charset}\r\nContent-Transfer-Encoding: 8bit\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(&mime::crlf(before.as_bytes()));
        out.extend_from_slice(&mime::crlf(middle));
        out.extend_from_slice(&mime::crlf(after.as_bytes()));
        out
    };

    if let Some((before, block, after)) = armor_block(&text, MESSAGE_BEGIN, MESSAGE_END) {
        let mut opened = decrypt(block.as_bytes(), sender, keys, now)?;
        if let Some(plain) = opened.entity.take() {
            opened.entity = Some(wrap(before, &plain, after));
        }
        return Ok(Some(opened));
    }
    if let Some((before, block, after)) = armor_block(&text, CLEARTEXT_BEGIN, CLEARTEXT_END) {
        let Ok((message, _)) = CleartextSignedMessage::from_string(block) else {
            return Ok(None);
        };
        let issuer = message
            .signatures()
            .first()
            .map(Issuer::of)
            .unwrap_or_default();
        let candidates = candidates(keys, sender, &issuer)?;
        let signature = judge(&candidates, &issuer, now, |verifier| {
            verifier.verifies_cleartext(&message)
        });
        return Ok(Some(Unprotected {
            security: MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: false,
                decrypted: false,
                signature: Some(signature),
            },
            entity: Some(wrap(before, message.signed_text().as_bytes(), after)),
            learned: None,
        }));
    }
    Ok(None)
}

/// The text before, the armor block (with its end line) and the text after.
fn armor_block<'a>(text: &'a str, begin: &str, end: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let start = text.find(begin)?;
    let tail = text.get(start..)?;
    let stop = tail.find(end)?.checked_add(end.len())?;
    Some((
        text.get(..start)?,
        tail.get(..stop)?,
        tail.get(stop..)?.trim_start_matches(['\r', '\n']),
    ))
}
