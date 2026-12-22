//! Protecting an outgoing entity with OpenPGP: `multipart/signed` with a
//! detached signature, and `multipart/encrypted` (RFC 3156), whose payload
//! carries the signature inside when the message is signed too.

use fluxmail_engine::{CryptoError, Protect, ProtectFile, StoredKey};
use pgp::composed::{
    CleartextSignedMessage, DetachedSignature, DummyReader, Encryption, MessageBuilder,
    SignedPublicKey, SignedSecretKey, SubpacketConfig,
};
use pgp::crypto::aead::{AeadAlgorithm, ChunkSize};
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::packet::{SignatureConfig, SignatureType, Subpacket, SubpacketData};
use pgp::ser::Serialize as _;
use pgp::types::{CompressionAlgorithm, KeyDetails, KeyVersion, Password, SigningKey};

use super::keys::{
    EncryptionTarget, SigningTarget, armor_options, encryption_target, fingerprint_hex, malformed,
    parse_public, parse_secret, signature_hash, signing_target, timestamp,
};
use crate::mime;

/// A key to encrypt to.
struct Recipient {
    key: SignedPublicKey,
    /// The message must not name the key (RFC 9580 section 5.1.8).
    hidden: bool,
}

/// The sender's signing key, both halves.
struct Signer {
    secret: SignedSecretKey,
    public: SignedPublicKey,
}

fn load_signer(key: &StoredKey) -> Result<Signer, CryptoError> {
    let Some(secret) = key.secret.as_deref() else {
        return Err(CryptoError::Unusable(
            "the signing key has no secret part".into(),
        ));
    };
    Ok(Signer {
        secret: parse_secret(secret)?,
        public: parse_public(&key.public)?,
    })
}

pub(crate) fn protect(request: &Protect<'_>, now: i64) -> Result<Vec<u8>, CryptoError> {
    let signer = request.sign.map(load_signer).transpose()?;
    let recipients = recipients_of(request.encrypt_to, request.hidden_to, signer.as_ref())?;
    let entity = mime::canonicalize(request.entity);
    match (signer, recipients.is_empty(), request.inline) {
        (None, true, _) => Err(CryptoError::Malformed(
            "nothing to do: neither signing nor encrypting".into(),
        )),
        (Some(signer), true, false) => sign_only(&entity, &signer, now),
        (Some(signer), true, true) => inline_signed(&entity, &signer, now),
        (signer, false, false) => encrypt(entity, signer.as_ref(), &recipients, now),
        (signer, false, true) => inline_encrypted(&entity, signer.as_ref(), &recipients, now),
    }
}

/// One file of an inline message: encrypted as a binary OpenPGP message, or
/// only signed, as a binary detached signature. The bytes are what they
/// are: no canonical form, no text.
pub(crate) fn protect_file(request: &ProtectFile<'_>, now: i64) -> Result<Vec<u8>, CryptoError> {
    let signer = request.sign.map(load_signer).transpose()?;
    let recipients = recipients_of(request.encrypt_to, request.hidden_to, signer.as_ref())?;
    match (signer, recipients.is_empty()) {
        (None, true) => Err(CryptoError::Malformed(
            "nothing to do: neither signing nor encrypting".into(),
        )),
        (Some(signer), true) => detached(&signer, request.data, now)?
            .1
            .to_bytes()
            .map_err(malformed),
        (signer, false) => encrypt_binary(request.data.to_vec(), signer.as_ref(), &recipients, now),
    }
}

/// The keys to encrypt to, each once (named when it is both named and
/// hidden), and the signer's own among them when there is anyone to encrypt
/// to, so the sent copy stays readable.
fn recipients_of(
    encrypt_to: &[&[u8]],
    hidden_to: &[&[u8]],
    signer: Option<&Signer>,
) -> Result<Vec<Recipient>, CryptoError> {
    let mut recipients: Vec<Recipient> = Vec::new();
    let mut add = |key: SignedPublicKey, hidden: bool| {
        if !recipients
            .iter()
            .any(|known| known.key.primary_key.fingerprint() == key.primary_key.fingerprint())
        {
            recipients.push(Recipient { key, hidden });
        }
    };
    for public in encrypt_to {
        add(parse_public(public)?, false);
    }
    if let Some(signer) = signer
        && !(encrypt_to.is_empty() && hidden_to.is_empty())
    {
        add(signer.public.clone(), false);
    }
    for public in hidden_to {
        add(parse_public(public)?, true);
    }
    Ok(recipients)
}

/// The hashed and unhashed subpackets of a signature: creation time from the
/// engine's clock, issuer fingerprint, and for v4 keys the issuer key id.
fn signature_subpackets(
    now: i64,
    signer: &dyn SigningKey,
) -> Result<(Vec<Subpacket>, Vec<Subpacket>), CryptoError> {
    let created = timestamp(now)?;
    let hashed = vec![
        Subpacket::critical(SubpacketData::SignatureCreationTime(created)).map_err(malformed)?,
        Subpacket::regular(SubpacketData::IssuerFingerprint(signer.fingerprint()))
            .map_err(malformed)?,
    ];
    let mut unhashed = Vec::new();
    if signer.version() <= KeyVersion::V4 {
        unhashed.push(
            Subpacket::regular(SubpacketData::IssuerKeyId(signer.legacy_key_id()))
                .map_err(malformed)?,
        );
    }
    Ok((hashed, unhashed))
}

fn subpackets(now: i64, signer: &dyn SigningKey) -> Result<SubpacketConfig, CryptoError> {
    let (hashed, unhashed) = signature_subpackets(now, signer)?;
    Ok(SubpacketConfig::UserDefined { hashed, unhashed })
}

fn signing_key(signer: &Signer, now: i64) -> Result<&dyn SigningKey, CryptoError> {
    match signing_target(&signer.secret, &signer.public, now) {
        Some(SigningTarget::Primary(key)) => Ok(key),
        Some(SigningTarget::Subkey(subkey)) => Ok(&subkey.key),
        None => Err(cannot_sign(signer)),
    }
}

fn cannot_sign(signer: &Signer) -> CryptoError {
    CryptoError::Unusable(format!(
        "the key {} cannot sign: it has no signing key, or is expired or revoked",
        fingerprint_hex(&signer.public.primary_key)
    ))
}

/// The `micalg` parameter (RFC 3156 section 5) of a hash.
fn micalg(hash: HashAlgorithm) -> &'static str {
    match hash {
        HashAlgorithm::Sha384 => "pgp-sha384",
        HashAlgorithm::Sha512 => "pgp-sha512",
        HashAlgorithm::Sha224 => "pgp-sha224",
        HashAlgorithm::Sha3_256 => "pgp-sha3-256",
        HashAlgorithm::Sha3_512 => "pgp-sha3-512",
        _ => "pgp-sha256",
    }
}

/// The detached signature of `data` by `signer`, and the hash it uses.
fn detached(
    signer: &Signer,
    data: &[u8],
    now: i64,
) -> Result<(HashAlgorithm, DetachedSignature), CryptoError> {
    let (hash, signature) = match signing_target(&signer.secret, &signer.public, now)
        .ok_or_else(|| cannot_sign(signer))?
    {
        SigningTarget::Primary(key) => {
            let hash = signature_hash(key.hash_alg());
            let config = subpackets(now, key)?;
            (
                hash,
                DetachedSignature::sign_binary_data_with_subpackets(
                    rand::rngs::OsRng,
                    key,
                    &Password::empty(),
                    hash,
                    data,
                    config,
                ),
            )
        }
        SigningTarget::Subkey(subkey) => {
            let hash = signature_hash(subkey.key.hash_alg());
            let config = subpackets(now, &subkey.key)?;
            (
                hash,
                DetachedSignature::sign_binary_data_with_subpackets(
                    rand::rngs::OsRng,
                    &subkey.key,
                    &Password::empty(),
                    hash,
                    data,
                    config,
                ),
            )
        }
    };
    let signature = signature.map_err(|error| CryptoError::Failed(error.to_string()))?;
    Ok((hash, signature))
}

fn sign_only(entity: &[u8], signer: &Signer, now: i64) -> Result<Vec<u8>, CryptoError> {
    if mime::has_8bit(entity) {
        return Err(CryptoError::Malformed(
            "a signed entity must be 7-bit: encode it as quoted-printable or base64".into(),
        ));
    }
    let (hash, signature) = detached(signer, entity, now)?;
    let armored = signature
        .to_armored_string(armor_options())
        .map_err(malformed)?;
    let armored = String::from_utf8_lossy(&mime::crlf(armored.as_bytes())).into_owned();

    let boundary = mime::boundary(&[entity]);
    let mut out = Vec::with_capacity(
        entity
            .len()
            .saturating_add(armored.len())
            .saturating_add(700),
    );
    out.extend_from_slice(
        format!(
            "Content-Type: multipart/signed; protocol=\"application/pgp-signature\";\r\n micalg={}; boundary=\"{boundary}\"\r\n\r\n\
             This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n\
             --{boundary}\r\n",
            micalg(hash)
        )
        .as_bytes(),
    );
    out.extend_from_slice(entity);
    out.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\n\
             Content-Type: application/pgp-signature; name=\"signature.asc\"\r\n\
             Content-Description: OpenPGP digital signature\r\n\
             Content-Disposition: attachment; filename=\"signature.asc\"\r\n\r\n\
             {armored}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    Ok(out)
}

fn encrypt(
    entity: Vec<u8>,
    signer: Option<&Signer>,
    recipients: &[Recipient],
    now: i64,
) -> Result<Vec<u8>, CryptoError> {
    let armored = encrypt_armored(entity, signer, recipients, now)?;
    let boundary = mime::boundary(&[armored.as_bytes()]);
    Ok(format!(
        "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\";\r\n boundary=\"{boundary}\"\r\n\r\n\
         This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n\
         --{boundary}\r\n\
         Content-Type: application/pgp-encrypted\r\n\
         Content-Description: PGP/MIME version identification\r\n\r\n\
         Version: 1\r\n\r\n\
         --{boundary}\r\n\
         Content-Type: application/octet-stream; name=\"encrypted.asc\"\r\n\
         Content-Description: OpenPGP encrypted message\r\n\
         Content-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n\
         {armored}\r\n--{boundary}--\r\n"
    )
    .into_bytes())
}

/// `entity` as an armored OpenPGP message to every recipient, signed inside
/// by `signer` when set; CRLF line ends. When every recipient has a version 6
/// key (RFC 9580) the message is AEAD protected (SEIPD version 2), which
/// software that reads such keys reads; otherwise it is SEIPD version 1,
/// which every OpenPGP program reads.
fn encrypt_armored(
    entity: Vec<u8>,
    signer: Option<&Signer>,
    recipients: &[Recipient],
    now: i64,
) -> Result<String, CryptoError> {
    let armored = encrypt_with(entity, signer, recipients, now, Output::Armored)?;
    Ok(String::from_utf8_lossy(&mime::crlf(&armored)).into_owned())
}

/// `data` as a binary OpenPGP message to every recipient, signed inside by
/// `signer` when set; SEIPD version as in [`encrypt_armored`].
fn encrypt_binary(
    data: Vec<u8>,
    signer: Option<&Signer>,
    recipients: &[Recipient],
    now: i64,
) -> Result<Vec<u8>, CryptoError> {
    encrypt_with(data, signer, recipients, now, Output::Binary)
}

/// How an encrypted message is written out.
#[derive(Clone, Copy)]
enum Output {
    /// ASCII armor (RFC 9580 section 6).
    Armored,
    /// OpenPGP packets as they are.
    Binary,
}

/// Builds the encrypted (and signed) message of `entity` and writes it out
/// as `output` says.
fn encrypt_with(
    entity: Vec<u8>,
    signer: Option<&Signer>,
    recipients: &[Recipient],
    now: i64,
    output: Output,
) -> Result<Vec<u8>, CryptoError> {
    let mut rng = rand::rngs::OsRng;
    let targets = recipients
        .iter()
        .map(|Recipient { key, hidden }| {
            let target = encryption_target(key, now).ok_or_else(|| {
                CryptoError::Unusable(format!(
                    "the key {} cannot encrypt: it has no encryption subkey, or is expired or revoked",
                    fingerprint_hex(&key.primary_key)
                ))
            })?;
            Ok((target, *hidden))
        })
        .collect::<Result<Vec<_>, CryptoError>>()?;
    let failed = |error: pgp::errors::Error| CryptoError::Failed(error.to_string());
    let source = MessageBuilder::from_bytes("", entity);
    if recipients
        .iter()
        .all(|recipient| recipient.key.primary_key.version() == KeyVersion::V6)
    {
        let mut builder = source.seipd_v2(
            &mut rng,
            SymmetricKeyAlgorithm::AES256,
            AeadAlgorithm::Ocb,
            ChunkSize::default(),
        );
        for target in &targets {
            match target {
                (EncryptionTarget::Subkey(subkey), false) => {
                    builder.encrypt_to_key(&mut rng, *subkey)
                }
                (EncryptionTarget::Subkey(subkey), true) => {
                    builder.encrypt_to_key_anonymous(&mut rng, *subkey)
                }
                (EncryptionTarget::Primary(key), false) => builder.encrypt_to_key(&mut rng, *key),
                (EncryptionTarget::Primary(key), true) => {
                    builder.encrypt_to_key_anonymous(&mut rng, *key)
                }
            }
            .map_err(failed)?;
        }
        write_message(builder, signer, now, output)
    } else {
        let mut builder = source.seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        for target in &targets {
            match target {
                (EncryptionTarget::Subkey(subkey), false) => {
                    builder.encrypt_to_key(&mut rng, *subkey)
                }
                (EncryptionTarget::Subkey(subkey), true) => {
                    builder.encrypt_to_key_anonymous(&mut rng, *subkey)
                }
                (EncryptionTarget::Primary(key), false) => builder.encrypt_to_key(&mut rng, *key),
                (EncryptionTarget::Primary(key), true) => {
                    builder.encrypt_to_key_anonymous(&mut rng, *key)
                }
            }
            .map_err(failed)?;
        }
        write_message(builder, signer, now, output)
    }
}

/// The message `builder` makes, signed by `signer` when set, compressed and
/// written out as `output` says.
fn write_message<'a, E: Encryption>(
    mut builder: MessageBuilder<'a, DummyReader, E>,
    signer: Option<&'a Signer>,
    now: i64,
    output: Output,
) -> Result<Vec<u8>, CryptoError> {
    if let Some(signer) = signer {
        let key = signing_key(signer, now)?;
        builder.sign_with_subpackets(
            key,
            Password::empty(),
            signature_hash(key.hash_alg()),
            subpackets(now, key)?,
        );
    }
    builder.compression(CompressionAlgorithm::ZLIB);
    let rng = rand::rngs::OsRng;
    match output {
        Output::Armored => builder
            .to_armored_string(rng, armor_options())
            .map(String::into_bytes),
        Output::Binary => builder.to_vec(rng),
    }
    .map_err(|error| CryptoError::Failed(error.to_string()))
}

/// Inline PGP, signed only: the text of the entity as a cleartext signature
/// (RFC 9580 section 7).
fn inline_signed(entity: &[u8], signer: &Signer, now: i64) -> Result<Vec<u8>, CryptoError> {
    let text = plain_text(entity)?;
    let armored = match signing_target(&signer.secret, &signer.public, now)
        .ok_or_else(|| cannot_sign(signer))?
    {
        SigningTarget::Primary(key) => cleartext(key, &text, now)?,
        SigningTarget::Subkey(subkey) => cleartext(&subkey.key, &text, now)?,
    };
    Ok(text_entity(&armored))
}

/// Inline PGP, encrypted, and signed inside when `signer` is set: the text
/// of the entity as an armored OpenPGP message.
fn inline_encrypted(
    entity: &[u8],
    signer: Option<&Signer>,
    recipients: &[Recipient],
    now: i64,
) -> Result<Vec<u8>, CryptoError> {
    let text = plain_text(entity)?;
    let armored = encrypt_armored(text.into_bytes(), signer, recipients, now)?;
    Ok(text_entity(&armored))
}

/// The text of a single `text/plain` entity, decoded; anything else cannot
/// be protected in place.
fn plain_text(entity: &[u8]) -> Result<String, CryptoError> {
    let parsed = mime::Entity::split(entity);
    let kind = parsed.content_type();
    if kind.essence != "text/plain" {
        return Err(CryptoError::Unsupported(format!(
            "inline OpenPGP protects a text/plain body, not {}",
            kind.essence
        )));
    }
    if let Some(charset) = kind.param("charset")
        && !charset.eq_ignore_ascii_case("utf-8")
        && !charset.eq_ignore_ascii_case("us-ascii")
    {
        return Err(CryptoError::Unsupported(format!(
            "inline OpenPGP in the character set {charset}: use UTF-8"
        )));
    }
    let body = mime::decode_transfer(
        parsed.body,
        parsed.header("content-transfer-encoding").as_deref(),
    );
    String::from_utf8(body)
        .map_err(|_| CryptoError::Malformed("the text body is not valid UTF-8".into()))
}

/// A cleartext signature of `text` by `key`, armored.
fn cleartext<K: SigningKey>(key: &K, text: &str, now: i64) -> Result<String, CryptoError> {
    let (hashed, unhashed) = signature_subpackets(now, key)?;
    let mut config = SignatureConfig::v4(
        SignatureType::Text,
        key.algorithm(),
        signature_hash(key.hash_alg()),
    );
    config.hashed_subpackets = hashed;
    config.unhashed_subpackets = unhashed;
    CleartextSignedMessage::new(text, config, key, &Password::empty())
        .map_err(|error| CryptoError::Failed(error.to_string()))?
        .to_armored_string(armor_options())
        .map_err(malformed)
}

/// The outer entity of an inline message: `body` as plain text, in
/// quoted-printable when it has 8-bit characters or very long lines.
fn text_entity(body: &str) -> Vec<u8> {
    let body = mime::crlf(body.as_bytes());
    let plain = !mime::has_8bit(&body)
        && body
            .split(|&byte| byte == b'\n')
            .all(|line| line.len() <= 990);
    let (encoding, body) = if plain {
        ("7bit", body)
    } else {
        (
            "quoted-printable",
            mime::encode_quoted_printable(&body).into_bytes(),
        )
    };
    let mut out = format!(
        "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n"
    )
    .into_bytes();
    out.extend_from_slice(&body);
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out
}
