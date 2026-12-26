//! Opening a received OpenPGP message: PGP/MIME `multipart/encrypted` and
//! `multipart/signed` (RFC 3156), and inline PGP in a plain text body.

use std::io::Cursor;

use fluxmail_engine::compose::mime_type_for;
use fluxmail_engine::parse::decode_charset;
use fluxmail_engine::{CryptoError, KeyLookup, KeyQuery, Unprotected};
use fluxmail_proto::{CryptoScheme, MessageSecurity, Signature, SignatureStatus};
use mail_parser::{MessageParser, html_to_text};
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
/// can say. `verify` answers the signature that a verifier checks.
fn judge<'s>(
    candidates: &[Candidate],
    issuer: &Issuer,
    now: i64,
    verify: impl Fn(&Verifier<'_>) -> Option<&'s pgp::packet::Signature>,
) -> Signature {
    for candidate in candidates {
        let made_by = verifiers(&candidate.key)
            .into_iter()
            .find_map(|verifier| verify(&verifier).map(|signature| (verifier, signature)));
        if let Some((verifier, signature)) = made_by {
            let summary = summarize(&candidate.key);
            // The signer's claim of when it signed is believed only for the
            // past, as with S/MIME.
            let signed_at = signature
                .created()
                .map_or(now, |created| keys::seconds(created).min(now));
            let live = verifier.live_at(signed_at);
            let trusted = candidate.for_sender && live && usable_at(&candidate.key, now);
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
                note: (!live).then(|| {
                    "the subkey that signed is revoked, or had expired by then".to_owned()
                }),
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
                            || keys
                                .verified(CryptoScheme::OpenPgp, &summarize(&key).fingerprint)?;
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

/// What [`unprotect`] opened.
pub(crate) struct Layer {
    pub opened: Unprotected,
    /// The message was protected in place (inline PGP): the parts it holds
    /// are opened already, and nothing nests in what is left.
    pub inline: bool,
}

pub(crate) fn unprotect(
    entity: &Entity<'_>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Option<Layer>, CryptoError> {
    let content_type = entity.content_type();
    let protocol = content_type.param("protocol").map(str::to_ascii_lowercase);
    let wrapped = |opened: Unprotected| Layer {
        opened,
        inline: false,
    };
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
            decrypt(&data, sender, keys, now).map(wrapped).map(Some)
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
            Ok(Some(wrapped(Unprotected {
                security: MessageSecurity {
                    scheme: CryptoScheme::OpenPgp,
                    encrypted: false,
                    decrypted: false,
                    signature: Some(signature),
                },
                entity: Some((*content).to_vec()),
                learned: None,
            })))
        }
        (
            "text/plain"
            | "text/html"
            | "multipart/mixed"
            | "multipart/alternative"
            | "multipart/related",
            _,
        ) => {
            let mut walk = Inline {
                sender,
                keys,
                now,
                security: None,
                pieces: Vec::new(),
                readable: false,
            };
            let mut shown = walk.entity(entity, 0)?;
            // Nothing was opened: what lies beside the protected parts is
            // shown all the same, and the encrypted files stay to be saved.
            if shown.is_none() && walk.readable && walk.security.is_some() {
                shown = Some([entity.head, b"\r\n", entity.body].concat());
            }
            Ok(walk.verdict().map(|security| Layer {
                opened: Unprotected {
                    security,
                    entity: shown,
                    learned: None,
                },
                inline: true,
            }))
        }
        _ => Ok(None),
    }
}

/// How deep inline PGP is looked for in nested multiparts.
const MAX_DEPTH: u8 = 4;

/// A walk through the parts of a message that may be protected in place:
/// the text and HTML parts that hold an armored block, and the attachments
/// that were encrypted one by one (`<name>.pgp`, `.gpg`, `.asc`).
struct Inline<'a> {
    sender: Option<&'a str>,
    keys: &'a dyn KeyLookup,
    now: i64,
    /// What the parts opened so far say: encrypted if any was, decrypted if
    /// all of those were, and the signature of the first text that has one
    /// (that of an attachment says nothing of the message). `None` while
    /// nothing protected was found.
    security: Option<MessageSecurity>,
    /// The signature on each piece of content the message shows, `None` for
    /// one that is not signed.
    pieces: Vec<Option<Signature>>,
    /// The message holds more than encrypted text that no key opened: text
    /// to read, or a file, encrypted or not.
    readable: bool,
}

impl Inline<'_> {
    /// What the whole message is worth once every part was seen. A signature
    /// in the text covers its own block and nothing around it, and the reader
    /// shows all of it as one message: it is as good as its signature only
    /// when every piece is signed as well by the same key.
    fn verdict(self) -> Option<MessageSecurity> {
        let mut security = self.security?;
        if let Some(signature) = &mut security.signature
            && matches!(
                signature.status,
                SignatureStatus::Valid | SignatureStatus::Unverified
            )
            && !self.pieces.iter().all(|piece| {
                piece.as_ref().is_some_and(|piece| {
                    piece.status == signature.status && piece.fingerprint == signature.fingerprint
                })
            })
        {
            signature.status = SignatureStatus::Untrusted;
            signature.note =
                Some("the signature covers only a part of what the message shows".to_owned());
        }
        Some(security)
    }

    fn note(&mut self, found: MessageSecurity, signs: bool) {
        let (found_encrypted, found_decrypted) = (found.encrypted, found.decrypted);
        let signature = if signs { found.signature } else { None };
        self.security = Some(match self.security.take() {
            None => MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: found_encrypted,
                decrypted: found_decrypted,
                signature,
            },
            Some(held) => {
                let encrypted = held.encrypted || found_encrypted;
                MessageSecurity {
                    scheme: CryptoScheme::OpenPgp,
                    encrypted,
                    decrypted: encrypted
                        && (!held.encrypted || held.decrypted)
                        && (!found_encrypted || found_decrypted),
                    signature: held.signature.or(signature),
                }
            }
        });
    }

    /// `entity` as it reads once opened: `None` when it is left as it is,
    /// and then it is not signed.
    fn entity(&mut self, entity: &Entity<'_>, depth: u8) -> Result<Option<Vec<u8>>, CryptoError> {
        if let Some(name) = encrypted_file_name(entity) {
            return self.file(entity, &name);
        }
        let content_type = entity.content_type();
        match content_type.essence.as_str() {
            "text/plain" => self.text(entity, false),
            "text/html" => self.text(entity, true),
            "multipart/mixed" | "multipart/alternative" | "multipart/related"
                if depth < MAX_DEPTH =>
            {
                self.multipart(entity, &content_type, depth)
            }
            _ => {
                self.pieces.push(None);
                self.readable = true;
                Ok(None)
            }
        }
    }

    fn text(&mut self, entity: &Entity<'_>, html: bool) -> Result<Option<Vec<u8>>, CryptoError> {
        let Some(Block { opened, alone }) = inline(entity, html, self.sender, self.keys, self.now)?
        else {
            let body = mime::decode_transfer(
                entity.body,
                entity.header("content-transfer-encoding").as_deref(),
            );
            if !body.trim_ascii().is_empty() {
                self.pieces.push(None);
                self.readable = true;
            }
            return Ok(None);
        };
        self.readable |= !alone || opened.entity.is_some();
        self.pieces.push(opened.security.signature.clone());
        if !alone {
            self.pieces.push(None);
        }
        self.note(opened.security, true);
        Ok(opened.entity)
    }

    fn multipart(
        &mut self,
        entity: &Entity<'_>,
        content_type: &mime::ContentType,
        depth: u8,
    ) -> Result<Option<Vec<u8>>, CryptoError> {
        let Some(boundary) = content_type.param("boundary") else {
            self.pieces.push(None);
            self.readable = true;
            return Ok(None);
        };
        let mut changed = false;
        let mut parts: Vec<(&[u8], Option<Vec<u8>>)> = Vec::new();
        for raw in mime::multipart_parts(entity.body, boundary) {
            let replaced = self.entity(&Entity::split(raw), depth.saturating_add(1))?;
            changed |= replaced.is_some();
            parts.push((raw, replaced));
        }
        if !changed {
            return Ok(None);
        }
        let mut out = entity.head.to_vec();
        out.extend_from_slice(b"\r\n");
        for (raw, replaced) in &parts {
            out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            out.extend_from_slice(replaced.as_deref().unwrap_or(raw));
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Ok(Some(out))
    }

    /// An attachment that may be an encrypted file: the file itself when a
    /// key opens it, named as it was before it was encrypted. A file that
    /// is no encrypted OpenPGP message, or that no key opens, stays as it
    /// is (the latter is noted as encrypted and not decrypted).
    fn file(&mut self, entity: &Entity<'_>, name: &str) -> Result<Option<Vec<u8>>, CryptoError> {
        self.readable = true;
        let data = mime::decode_transfer(
            entity.body,
            entity.header("content-transfer-encoding").as_deref(),
        );
        let message = match parse_message(&data) {
            Ok(message) if message.is_encrypted() => message,
            _ => {
                self.pieces.push(None);
                return Ok(None);
            }
        };
        let opened = decrypt_message(message, self.sender, self.keys, self.now)?;
        self.pieces.push(opened.security.signature.clone());
        self.note(opened.security, false);
        Ok(opened.entity.map(|plain| {
            let original = without_extension(name).filter(|stem| !stem.is_empty());
            file_entity(entity, original.unwrap_or("attachment"), &plain)
        }))
    }
}

/// The name of an attachment that looks like a file encrypted with OpenPGP:
/// `.pgp`, `.gpg` or `.asc` at its end.
fn encrypted_file_name(entity: &Entity<'_>) -> Option<String> {
    let mut head = entity.head.to_vec();
    head.extend_from_slice(b"\r\n");
    let message = MessageParser::new().parse(&head)?;
    let name = message.root_part().attachment_name()?.to_owned();
    without_extension(&name)?;
    Some(name)
}

/// `name` without its last extension, when that is one of an OpenPGP file.
fn without_extension(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    ["pgp", "gpg", "asc"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
        .then_some(stem)
}

/// The entity of a decrypted file: base64, named `name`, with the
/// disposition and `Content-ID` the encrypted one had.
fn file_entity(original: &Entity<'_>, name: &str, data: &[u8]) -> Vec<u8> {
    let disposition = original
        .header("content-disposition")
        .map(|value| mime::ContentType::parse(&value).essence)
        .filter(|kind| kind == "inline")
        .unwrap_or_else(|| "attachment".to_owned());
    let mut head = format!(
        "Content-Type: {}; {}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: {disposition}; {}\r\n",
        mime_type_for(name),
        parameter("name", name),
        parameter("filename", name),
    );
    if let Some(id) = original.header("content-id") {
        head.push_str(&format!("Content-ID: {id}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(mime::base64_lines(data).as_bytes());
    out
}

/// A `Content-Type` or `Content-Disposition` parameter: a quoted string,
/// or for a value that is not plain ASCII the form of RFC 2231.
fn parameter(attribute: &str, value: &str) -> String {
    if value
        .bytes()
        .all(|byte| byte.is_ascii() && !byte.is_ascii_control() && byte != b'"' && byte != b'\\')
    {
        return format!("{attribute}=\"{value}\"");
    }
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            for digit in [byte >> 4, byte & 0x0F] {
                if let Some(digit) = char::from_digit(u32::from(digit), 16) {
                    encoded.push(digit.to_ascii_uppercase());
                }
            }
        }
    }
    format!("{attribute}*=UTF-8''{encoded}")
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
    decrypt_message(parse_message(data)?, sender, keys, now)
}

/// [`decrypt`] for a message that is parsed already.
fn decrypt_message(
    message: Message<'static>,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Unprotected, CryptoError> {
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
                .then_some(signature)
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
        (verifier.verifies_detached(&signature, &exact)
            || (stripped != exact && verifier.verifies_detached(&signature, &stripped)))
        .then_some(&signature.signature)
    }))
}

const MESSAGE_BEGIN: &str = "-----BEGIN PGP MESSAGE-----";
const MESSAGE_END: &str = "-----END PGP MESSAGE-----";
const CLEARTEXT_BEGIN: &str = "-----BEGIN PGP SIGNED MESSAGE-----";
const CLEARTEXT_END: &str = "-----END PGP SIGNATURE-----";

/// The protected block [`inline`] found in a text part.
struct Block {
    opened: Unprotected,
    /// The part has no other text.
    alone: bool,
}

/// `bytes` as text with one character for each byte. A signature covers the
/// bytes of a charset that need not be UTF-8, and the armor around them is
/// ASCII: this way it is found without changing any of them.
fn characters(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The bytes [`characters`] made `text` of.
fn bytes(text: &str) -> Vec<u8> {
    text.chars()
        .filter_map(|character| u8::try_from(character).ok())
        .collect()
}

/// Inline PGP in one text part: an armored message or a cleartext signature
/// somewhere in its text. `html` says the part is HTML: the block is looked
/// for in the text the page shows, and the part becomes plain text. What
/// only looks like a block (a quoted, damaged or made-up one) is text.
fn inline(
    entity: &Entity<'_>,
    html: bool,
    sender: Option<&str>,
    keys: &dyn KeyLookup,
    now: i64,
) -> Result<Option<Block>, CryptoError> {
    let body = mime::decode_transfer(
        entity.body,
        entity.header("content-transfer-encoding").as_deref(),
    );
    let content_type = entity.content_type();
    let declared = content_type.param("charset");
    let (text, charset) = if html {
        let page = html_to_text(&decode_charset(declared, &body));
        (characters(page.as_bytes()), "utf-8")
    } else {
        (characters(&body), declared.unwrap_or("utf-8"))
    };
    let text = text.as_str();
    let wrap = |before: &str, middle: &[u8], after: &str| -> Vec<u8> {
        let mut out = format!(
            "Content-Type: text/plain; charset={charset}\r\nContent-Transfer-Encoding: 8bit\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(&mime::crlf(&bytes(before)));
        out.extend_from_slice(&mime::crlf(middle));
        out.extend_from_slice(&mime::crlf(&bytes(after)));
        out
    };
    let alone = |before: &str, after: &str| before.trim().is_empty() && after.trim().is_empty();

    if let Some((before, block, after)) = armor_block(text, MESSAGE_BEGIN, MESSAGE_END)
        && let Ok(message) = parse_message(block.as_bytes())
    {
        let mut opened = decrypt_message(message, sender, keys, now)?;
        if let Some(plain) = opened.entity.take() {
            opened.entity = Some(wrap(before, &plain, after));
        }
        return Ok(Some(Block {
            opened,
            alone: alone(before, after),
        }));
    }
    if let Some((before, block, after)) = armor_block(text, CLEARTEXT_BEGIN, CLEARTEXT_END) {
        let Ok((message, _)) = CleartextSignedMessage::from_string(block) else {
            return Ok(None);
        };
        let issuer = message
            .signatures()
            .first()
            .map(Issuer::of)
            .unwrap_or_default();
        let candidates = candidates(keys, sender, &issuer)?;
        let signed = bytes(&message.signed_text());
        let signature = judge(&candidates, &issuer, now, |verifier| {
            verifier.verified_cleartext(message.signatures(), &signed)
        });
        return Ok(Some(Block {
            opened: Unprotected {
                security: MessageSecurity {
                    scheme: CryptoScheme::OpenPgp,
                    encrypted: false,
                    decrypted: false,
                    signature: Some(signature),
                },
                entity: Some(wrap(before, &signed, after)),
                learned: None,
            },
            alone: alone(before, after),
        }));
    }
    Ok(None)
}

/// Where the first line of `text` that begins with `marker` has it. In the
/// middle of a line, as in a quote (`> `) or behind a dash escape, it marks
/// nothing.
fn marker_line(text: &str, marker: &str) -> Option<usize> {
    let mut at = 0_usize;
    for line in text.split_inclusive('\n') {
        let content = line.trim_start();
        if content.starts_with(marker) {
            return at.checked_add(line.len().checked_sub(content.len())?);
        }
        at = at.checked_add(line.len())?;
    }
    None
}

/// The text before, the armor block (with its end line) and the text after.
fn armor_block<'a>(text: &'a str, begin: &str, end: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let start = marker_line(text, begin)?;
    let tail = text.get(start..)?;
    let stop = marker_line(tail, end)?.checked_add(end.len())?;
    Some((
        text.get(..start)?,
        tail.get(..stop)?,
        tail.get(stop..)?.trim_start_matches(['\r', '\n']),
    ))
}
