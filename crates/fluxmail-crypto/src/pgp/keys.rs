//! OpenPGP keys: reading, cleaning, describing, generating and choosing the
//! component that signs or encrypts.

use std::io::Cursor;

use fluxmail_engine::{CryptoError, Generate, KeyMaterial};
use fluxmail_proto::{CryptoScheme, KeyAlgorithm, OpenPgpVersion};
use pgp::composed::{
    ArmorOptions, Deserializable, EncryptionCaps, KeyType, SecretKeyParamsBuilder,
    SignedKeyDetails, SignedPublicKey, SignedPublicSubKey, SignedSecretKey, SignedSecretSubKey,
    SubkeyParamsBuilder,
};
use pgp::crypto::aead::AeadAlgorithm;
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::packet::{KeyFlags, Signature, SignatureType};
use pgp::ser::Serialize;
use pgp::types::{
    CompressionAlgorithm, KeyDetails, KeyVersion, Password, SignedUser, Tag, Timestamp,
    VerifyingKey,
};

use super::lifecycle;

/// What the engine's key list shows of a public key.
#[derive(Debug, Clone)]
pub(crate) struct Summary {
    pub fingerprint: String,
    pub addresses: Vec<String>,
    pub names: Vec<String>,
    pub created: i64,
    pub expires: Option<i64>,
    pub revoked: bool,
}

pub(crate) fn malformed(error: impl std::fmt::Display) -> CryptoError {
    CryptoError::Malformed(error.to_string())
}

/// The armor options used everywhere: with the CRC24 footer, which some
/// older software and mail filters insist on.
pub(crate) fn armor_options() -> ArmorOptions<'static> {
    ArmorOptions {
        headers: None,
        include_checksum: true,
    }
}

/// Uppercase hex of a key's fingerprint.
pub(crate) fn fingerprint_hex(key: &impl KeyDetails) -> String {
    format!("{:X}", key.fingerprint())
}

pub(crate) fn timestamp(seconds: i64) -> Result<Timestamp, CryptoError> {
    u32::try_from(seconds)
        .map(Timestamp::from_secs)
        .map_err(|_| CryptoError::Failed("the time is outside what OpenPGP can express".into()))
}

pub(crate) fn seconds(timestamp: Timestamp) -> i64 {
    i64::from(timestamp.as_secs())
}

// ---------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------

/// A public key from its stored form (binary) or any armored or binary
/// OpenPGP public key; cleaned.
pub(crate) fn parse_public(bytes: &[u8]) -> Result<SignedPublicKey, CryptoError> {
    let (key, _) = SignedPublicKey::from_reader_single(Cursor::new(bytes)).map_err(malformed)?;
    clean_public(key)
}

/// A secret key from its stored form (armored, unprotected); cleaned.
pub(crate) fn parse_secret(text: &str) -> Result<SignedSecretKey, CryptoError> {
    let (key, _) =
        SignedSecretKey::from_reader_single(Cursor::new(text.as_bytes())).map_err(malformed)?;
    clean_secret(key)
}

/// Keeps what verifies: self-signatures of user ids, direct and revocation
/// signatures, subkey bindings. Third-party certifications go; a key
/// nothing binds is refused.
pub(crate) fn clean_public(key: SignedPublicKey) -> Result<SignedPublicKey, CryptoError> {
    let SignedPublicKey {
        primary_key,
        details,
        public_subkeys,
    } = key;
    let details = clean_details(&primary_key, details)?;
    let public_subkeys = public_subkeys
        .into_iter()
        .filter_map(|subkey| clean_subkey(&primary_key, subkey))
        .collect();
    Ok(SignedPublicKey::new(primary_key, details, public_subkeys))
}

pub(crate) fn clean_secret(key: SignedSecretKey) -> Result<SignedSecretKey, CryptoError> {
    let SignedSecretKey {
        primary_key,
        details,
        public_subkeys,
        secret_subkeys,
    } = key;
    let public = primary_key.public_key();
    let details = clean_details(public, details)?;
    let public_subkeys = public_subkeys
        .into_iter()
        .filter_map(|subkey| clean_subkey(public, subkey))
        .collect();
    let secret_subkeys = secret_subkeys
        .into_iter()
        .filter_map(|subkey| {
            let signatures = valid_bindings(public, subkey.key.public_key(), subkey.signatures);
            (!signatures.is_empty()).then(|| SignedSecretSubKey::new(subkey.key, signatures))
        })
        .collect();
    Ok(SignedSecretKey::new(
        primary_key,
        details,
        public_subkeys,
        secret_subkeys,
    ))
}

fn clean_details<K>(primary: &K, details: SignedKeyDetails) -> Result<SignedKeyDetails, CryptoError>
where
    K: VerifyingKey + Serialize,
{
    let SignedKeyDetails {
        revocation_signatures,
        direct_signatures,
        users,
        user_attributes: _,
    } = details;
    let revocations: Vec<Signature> = revocation_signatures
        .into_iter()
        .filter(|signature| signature.verify_key(primary).is_ok())
        .collect();
    let direct: Vec<Signature> = direct_signatures
        .into_iter()
        .filter(|signature| signature.verify_key(primary).is_ok())
        .collect();
    let users: Vec<SignedUser> = users
        .into_iter()
        .filter_map(|user| {
            let SignedUser { id, signatures } = user;
            let valid: Vec<Signature> = signatures
                .into_iter()
                .filter(|signature| {
                    signature
                        .verify_certification(primary, Tag::UserId, &id)
                        .is_ok()
                })
                .collect();
            // A user id whose newest self-signature revokes it is gone.
            let newest = valid.iter().max_by_key(|signature| signature.created())?;
            (newest.typ() != Some(SignatureType::CertRevocation)).then_some(SignedUser {
                id,
                signatures: valid,
            })
        })
        .collect();
    if users.is_empty() && direct.is_empty() {
        return Err(CryptoError::Malformed(
            "the key carries no valid self-signature".into(),
        ));
    }
    Ok(SignedKeyDetails::new(
        revocations,
        direct,
        users,
        Vec::new(),
    ))
}

fn clean_subkey<K>(primary: &K, subkey: SignedPublicSubKey) -> Option<SignedPublicSubKey>
where
    K: VerifyingKey + Serialize,
{
    let signatures = valid_bindings(primary, &subkey.key, subkey.signatures);
    (!signatures.is_empty()).then(|| SignedPublicSubKey::new(subkey.key, signatures))
}

/// The binding and revocation signatures of a subkey that verify, a signing
/// subkey's with its embedded back-signature.
fn valid_bindings<K, S>(primary: &K, subkey: &S, signatures: Vec<Signature>) -> Vec<Signature>
where
    K: VerifyingKey + Serialize,
    S: VerifyingKey + KeyDetails + Serialize,
{
    signatures
        .into_iter()
        .filter(|signature| {
            if signature.verify_subkey_binding(primary, subkey).is_err() {
                return false;
            }
            if signature.typ() == Some(SignatureType::SubkeyBinding) && signature.key_flags().sign()
            {
                return signature
                    .embedded_signature()
                    .is_some_and(|back| back.verify_primary_key_binding(subkey, primary).is_ok());
            }
            true
        })
        .collect()
}

// ---------------------------------------------------------------------
// Describing
// ---------------------------------------------------------------------

/// The address inside a user id: `Name <addr>`, `<addr>` or a bare address.
pub(crate) fn user_id_address(id: &str) -> Option<String> {
    let candidate = match (id.rfind('<'), id.rfind('>')) {
        (Some(open), Some(close)) if open < close => id.get(open.saturating_add(1)..close)?,
        _ => id.trim(),
    };
    let candidate = candidate.trim();
    (candidate.contains('@') && !candidate.contains(char::is_whitespace))
        .then(|| candidate.to_lowercase())
}

/// The self-signatures that state key properties, newest first. A version 6
/// key states them in its direct-key signatures (RFC 9580 section 5.2.3.13),
/// which come before the certifications of its user ids.
fn self_signatures(key: &SignedPublicKey) -> Vec<&Signature> {
    let mut signatures: Vec<&Signature> = key
        .details
        .direct_signatures
        .iter()
        .chain(
            key.details
                .users
                .iter()
                .flat_map(|user| user.signatures.iter()),
        )
        .filter(|signature| {
            matches!(
                signature.typ(),
                Some(
                    SignatureType::Key
                        | SignatureType::CertGeneric
                        | SignatureType::CertPersona
                        | SignatureType::CertCasual
                        | SignatureType::CertPositive
                )
            )
        })
        .collect();
    let direct_first = key.primary_key.version() == KeyVersion::V6;
    signatures.sort_by_key(|signature| {
        (
            direct_first && signature.typ() != Some(SignatureType::Key),
            std::cmp::Reverse(signature.created()),
        )
    });
    signatures
}

/// When the primary key expires, by its newest self-signature.
fn primary_expiry(key: &SignedPublicKey) -> Option<i64> {
    let created = seconds(key.primary_key.created_at());
    let lifetime = self_signatures(key)
        .first()?
        .key_expiration_time()?
        .as_secs();
    (lifetime > 0).then(|| created.saturating_add(i64::from(lifetime)))
}

pub(crate) fn summarize(key: &SignedPublicKey) -> Summary {
    let mut addresses = Vec::new();
    let mut names = Vec::new();
    for user in &key.details.users {
        let Some(id) = user.id.as_str() else { continue };
        names.push(id.to_owned());
        if let Some(address) = user_id_address(id)
            && !addresses.contains(&address)
        {
            addresses.push(address);
        }
    }
    Summary {
        fingerprint: fingerprint_hex(&key.primary_key),
        addresses,
        names,
        created: seconds(key.primary_key.created_at()),
        expires: primary_expiry(key),
        revoked: !key.details.revocation_signatures.is_empty(),
    }
}

/// Whether the key as a whole may be used at `now`.
pub(crate) fn usable_at(key: &SignedPublicKey, now: i64) -> bool {
    let summary = summarize(key);
    !summary.revoked && summary.expires.is_none_or(|expires| expires > now)
}

pub(crate) fn material(
    public: &SignedPublicKey,
    secret: Option<String>,
) -> Result<KeyMaterial, CryptoError> {
    let summary = summarize(public);
    Ok(KeyMaterial {
        scheme: CryptoScheme::OpenPgp,
        fingerprint: summary.fingerprint,
        addresses: summary.addresses,
        names: summary.names,
        created: summary.created,
        expires: summary.expires,
        revoked: summary.revoked,
        public: public.to_bytes().map_err(malformed)?,
        secret,
    })
}

// ---------------------------------------------------------------------
// Choosing components
// ---------------------------------------------------------------------

/// A subkey's newest binding signature, when no revocation applies.
fn live_binding(subkey: &SignedPublicSubKey) -> Option<&Signature> {
    if subkey
        .signatures
        .iter()
        .any(|signature| signature.typ() == Some(SignatureType::SubkeyRevocation))
    {
        return None;
    }
    subkey
        .signatures
        .iter()
        .filter(|signature| signature.typ() == Some(SignatureType::SubkeyBinding))
        .max_by_key(|signature| signature.created())
}

/// When a subkey made at `created` ends, by its `binding`.
fn subkey_expiry(created: Timestamp, binding: &Signature) -> Option<i64> {
    binding
        .key_expiration_time()
        .map(|lifetime| lifetime.as_secs())
        .filter(|&lifetime| lifetime > 0)
        .map(|lifetime| seconds(created).saturating_add(i64::from(lifetime)))
}

fn subkey_expired(created: Timestamp, binding: &Signature, now: i64) -> bool {
    subkey_expiry(created, binding).is_some_and(|expires| expires <= now)
}

/// What the primary key may do, by its newest self-signature that says.
fn primary_flags(key: &SignedPublicKey) -> Option<KeyFlags> {
    self_signatures(key)
        .into_iter()
        .map(Signature::key_flags)
        .find(|flags| *flags != KeyFlags::default())
}

/// The component an encrypted message goes to.
pub(crate) enum EncryptionTarget<'a> {
    Subkey(&'a SignedPublicSubKey),
    Primary(&'a SignedPublicKey),
}

/// The newest valid encryption subkey, or the primary key when it can
/// encrypt itself; `None` when the key as a whole is unusable at `now`.
pub(crate) fn encryption_target(key: &SignedPublicKey, now: i64) -> Option<EncryptionTarget<'_>> {
    if !usable_at(key, now) {
        return None;
    }
    let subkey = key
        .public_subkeys
        .iter()
        .filter(|subkey| subkey.key.algorithm().can_encrypt())
        .filter_map(|subkey| {
            let binding = live_binding(subkey)?;
            let flags = binding.key_flags();
            let wanted = flags.encrypt_comms() || flags.encrypt_storage();
            (wanted && !subkey_expired(subkey.key.created_at(), binding, now)).then_some(subkey)
        })
        .max_by_key(|subkey| subkey.key.created_at());
    if let Some(subkey) = subkey {
        return Some(EncryptionTarget::Subkey(subkey));
    }
    let primary_may = key.primary_key.algorithm().can_encrypt()
        && primary_flags(key).is_none_or(|flags| flags.encrypt_comms() || flags.encrypt_storage());
    primary_may.then_some(EncryptionTarget::Primary(key))
}

/// A component that signs, found in a secret key.
pub(crate) enum SigningTarget<'a> {
    Primary(&'a pgp::packet::SecretKey),
    Subkey(&'a SignedSecretSubKey),
}

/// The newest valid signing-capable component of a secret key.
pub(crate) fn signing_target<'a>(
    secret: &'a SignedSecretKey,
    public: &SignedPublicKey,
    now: i64,
) -> Option<SigningTarget<'a>> {
    if !usable_at(public, now) {
        return None;
    }
    let subkey = secret
        .secret_subkeys
        .iter()
        .filter(|subkey| subkey.key.algorithm().can_sign())
        .filter_map(|subkey| {
            let binding = subkey
                .signatures
                .iter()
                .filter(|signature| signature.typ() == Some(SignatureType::SubkeyBinding))
                .max_by_key(|signature| signature.created())?;
            let revoked = subkey
                .signatures
                .iter()
                .any(|signature| signature.typ() == Some(SignatureType::SubkeyRevocation));
            (!revoked
                && binding.key_flags().sign()
                && !subkey_expired(subkey.key.created_at(), binding, now))
            .then_some(subkey)
        })
        .max_by_key(|subkey| subkey.key.created_at());
    let primary_may = secret.primary_key.algorithm().can_sign()
        && primary_flags(public).is_none_or(|flags| flags.sign());
    match (subkey, primary_may) {
        (Some(subkey), true) if subkey.key.created_at() > secret.primary_key.created_at() => {
            Some(SigningTarget::Subkey(subkey))
        }
        (_, true) => Some(SigningTarget::Primary(&secret.primary_key)),
        (Some(subkey), false) => Some(SigningTarget::Subkey(subkey)),
        (None, false) => None,
    }
}

enum Component<'a> {
    Primary(&'a pgp::packet::PublicKey),
    Subkey(&'a pgp::packet::PublicSubkey),
}

/// One component that can check a signature: the primary key or a
/// signing-capable subkey.
pub(crate) struct Verifier<'a> {
    component: Component<'a>,
    /// Not a subkey that is revoked or no longer bound to sign.
    usable: bool,
    /// When a subkey ends.
    expires: Option<i64>,
}

impl Verifier<'_> {
    /// Whether a signature the component made at `at` counts: a revocation
    /// takes back earlier ones too, an expiry does not. For the primary key
    /// both are a question about the whole key: see [`usable_at`].
    pub fn live_at(&self, at: i64) -> bool {
        self.usable && self.expires.is_none_or(|expires| expires > at)
    }

    /// For checking a signature inside a message.
    pub fn key(&self) -> &dyn VerifyingKey {
        match self.component {
            Component::Primary(key) => key,
            Component::Subkey(key) => key,
        }
    }

    pub fn verifies_detached(
        &self,
        signature: &pgp::composed::DetachedSignature,
        data: &[u8],
    ) -> bool {
        match self.component {
            Component::Primary(key) => signature.verify(key, data).is_ok(),
            Component::Subkey(key) => signature.verify(key, data).is_ok(),
        }
    }

    /// The one of the signatures of a cleartext signed message that is over
    /// `text`: its text without dash escapes and trailing blanks, with CRLF
    /// line endings, in the charset it was signed in.
    pub fn verified_cleartext<'s>(
        &self,
        signatures: &'s [Signature],
        text: &[u8],
    ) -> Option<&'s Signature> {
        signatures.iter().find(|signature| match self.component {
            Component::Primary(key) => signature.verify(key, text).is_ok(),
            Component::Subkey(key) => signature.verify(key, text).is_ok(),
        })
    }
}

/// The components a signature by `key` may come from: the primary key and
/// its signing-capable subkeys. One that is revoked or expired is among
/// them, so that its signature is not taken for one over other text.
pub(crate) fn verifiers(key: &SignedPublicKey) -> Vec<Verifier<'_>> {
    let mut keys = vec![Verifier {
        component: Component::Primary(&key.primary_key),
        usable: true,
        expires: None,
    }];
    for subkey in &key.public_subkeys {
        let signs = subkey.signatures.iter().any(|signature| {
            signature.typ() == Some(SignatureType::SubkeyBinding) && signature.key_flags().sign()
        });
        if signs {
            let binding = live_binding(subkey).filter(|binding| binding.key_flags().sign());
            keys.push(Verifier {
                component: Component::Subkey(&subkey.key),
                usable: binding.is_some(),
                expires: binding
                    .and_then(|binding| subkey_expiry(subkey.key.created_at(), binding)),
            });
        }
    }
    keys
}

/// Every fingerprint of the key: the primary's, then its subkeys'.
pub(crate) fn all_fingerprints(key: &SignedPublicKey) -> Vec<String> {
    let mut all = vec![fingerprint_hex(&key.primary_key)];
    all.extend(
        key.public_subkeys
            .iter()
            .map(|subkey| fingerprint_hex(&subkey.key)),
    );
    all
}

/// The hash a signature by a key should use: its natural one, never below
/// SHA-256.
pub(crate) fn signature_hash(natural: HashAlgorithm) -> HashAlgorithm {
    match natural {
        HashAlgorithm::Sha384
        | HashAlgorithm::Sha512
        | HashAlgorithm::Sha3_256
        | HashAlgorithm::Sha3_512 => natural,
        _ => HashAlgorithm::Sha256,
    }
}

// ---------------------------------------------------------------------
// Import, generation, export
// ---------------------------------------------------------------------

/// Reads OpenPGP keys, armored or binary, possibly several, public or
/// secret. Passphrase-protected secret keys are unlocked and kept bare.
pub(crate) fn import(
    data: &[u8],
    passphrase: Option<&str>,
) -> Result<Vec<KeyMaterial>, CryptoError> {
    let mut out = Vec::new();
    for block in blocks(data) {
        match block {
            Block::Public(bytes) => {
                for key in SignedPublicKey::from_reader_many(Cursor::new(bytes))
                    .map_err(malformed)?
                    .0
                {
                    let key = clean_public(key.map_err(malformed)?)?;
                    out.push(material(&key, None)?);
                }
            }
            Block::Secret(bytes) => {
                for key in SignedSecretKey::from_reader_many(Cursor::new(bytes))
                    .map_err(malformed)?
                    .0
                {
                    let key = unlock(key.map_err(malformed)?, passphrase)?;
                    let key = clean_secret(key)?;
                    let public = key.to_public_key();
                    let armored = key.to_armored_string(armor_options()).map_err(malformed)?;
                    out.push(material(&public, Some(armored))?);
                }
            }
        }
    }
    if out.is_empty() {
        return Err(CryptoError::Malformed("no OpenPGP key found".into()));
    }
    Ok(out)
}

/// The keys a Web Key Directory or a keyserver served for `address`, which
/// the engine may offer: public keys with a valid user id naming `address`,
/// not revoked or expired at `now`, able to encrypt. Each is cut down to the
/// user ids naming `address`: the directory vouches for that address only,
/// and the others must not become addresses the engine finds the key for.
pub(crate) fn discovered(
    data: &[u8],
    address: &str,
    now: i64,
) -> Result<Vec<KeyMaterial>, CryptoError> {
    let address = address.trim().to_lowercase();
    let mut found = false;
    let mut out: Vec<KeyMaterial> = Vec::new();
    for block in blocks(data) {
        let Block::Public(bytes) = block else {
            continue;
        };
        let Ok((keys, _)) = SignedPublicKey::from_reader_many(Cursor::new(bytes)) else {
            continue;
        };
        for key in keys {
            // A key that fails to parse ends this block: what follows it
            // cannot be told apart from its remains.
            let Ok(key) = key else { break };
            let Ok(key) = clean_public(key) else { continue };
            found = true;
            let users: Vec<SignedUser> = key
                .details
                .users
                .iter()
                .filter(|user| {
                    user.id
                        .as_str()
                        .and_then(user_id_address)
                        .is_some_and(|named| named == address)
                })
                .cloned()
                .collect();
            if users.is_empty() || encryption_target(&key, now).is_none() {
                continue;
            }
            let details = SignedKeyDetails::new(
                key.details.revocation_signatures.clone(),
                key.details.direct_signatures.clone(),
                users,
                Vec::new(),
            );
            let cut =
                SignedPublicKey::new(key.primary_key.clone(), details, key.public_subkeys.clone());
            let material = material(&cut, None)?;
            if !out
                .iter()
                .any(|kept| kept.fingerprint == material.fingerprint)
            {
                out.push(material);
            }
        }
    }
    if !found {
        return Err(CryptoError::Malformed("no OpenPGP public key found".into()));
    }
    Ok(out)
}

/// The key `held` with the self-signatures, revocations and subkeys of
/// `received`, another copy of it. Both were cleaned when they were read, so
/// all of it is the owner's word, and the newest signature decides as in any
/// key. User ids for addresses `held` does not name are left out.
pub(crate) fn renew(held: &[u8], received: &[u8]) -> Result<KeyMaterial, CryptoError> {
    let mut key = parse_public(held)?;
    let received = parse_public(received)?;
    if key.primary_key.fingerprint() != received.primary_key.fingerprint() {
        return Err(CryptoError::Malformed(
            "the two are not copies of one key".into(),
        ));
    }
    let addresses = summarize(&key).addresses;
    let details = received.details;
    add_signatures(
        &mut key.details.revocation_signatures,
        details.revocation_signatures,
    );
    add_signatures(
        &mut key.details.direct_signatures,
        details.direct_signatures,
    );
    for user in details.users {
        if let Some(known) = key
            .details
            .users
            .iter_mut()
            .find(|known| known.id.id() == user.id.id())
        {
            add_signatures(&mut known.signatures, user.signatures);
        } else if user
            .id
            .as_str()
            .and_then(user_id_address)
            .is_some_and(|address| addresses.contains(&address))
        {
            key.details.users.push(user);
        }
    }
    for subkey in received.public_subkeys {
        match key
            .public_subkeys
            .iter_mut()
            .find(|known| known.key.fingerprint() == subkey.key.fingerprint())
        {
            Some(known) => add_signatures(&mut known.signatures, subkey.signatures),
            None => key.public_subkeys.push(subkey),
        }
    }
    material(&key, None)
}

fn add_signatures(known: &mut Vec<Signature>, more: Vec<Signature>) {
    for signature in more {
        if !known.contains(&signature) {
            known.push(signature);
        }
    }
}

/// Removes the passphrase protection of every secret component.
pub(crate) fn unlock(
    mut key: SignedSecretKey,
    passphrase: Option<&str>,
) -> Result<SignedSecretKey, CryptoError> {
    let locked = key.primary_key.secret_params().is_encrypted()
        || key
            .secret_subkeys
            .iter()
            .any(|subkey| subkey.key.secret_params().is_encrypted());
    if !locked {
        return Ok(key);
    }
    let Some(passphrase) = passphrase else {
        return Err(CryptoError::PassphraseRequired);
    };
    let password = Password::from(passphrase);
    key.primary_key
        .remove_password(&password)
        .map_err(|_| CryptoError::WrongPassphrase)?;
    for subkey in &mut key.secret_subkeys {
        subkey
            .key
            .remove_password(&password)
            .map_err(|_| CryptoError::WrongPassphrase)?;
    }
    Ok(key)
}

enum Block<'a> {
    Public(&'a [u8]),
    Secret(&'a [u8]),
}

/// Splits import data into public and secret key blocks: the armor blocks
/// of a text, or the whole of a binary file by its first packet.
fn blocks(data: &[u8]) -> Vec<Block<'_>> {
    let Some(&first) = data.iter().find(|byte| !byte.is_ascii_whitespace()) else {
        return Vec::new();
    };
    if first & 0x80 != 0 {
        // A binary packet stream: new format tag in bits 0-5, old in 2-5.
        let tag = if first & 0x40 != 0 {
            first & 0x3f
        } else {
            (first >> 2) & 0x0f
        };
        return match tag {
            5 => vec![Block::Secret(data)],
            6 => vec![Block::Public(data)],
            _ => Vec::new(),
        };
    }
    let mut out = Vec::new();
    for (marker, is_secret) in [
        ("-----BEGIN PGP PUBLIC KEY BLOCK-----", false),
        ("-----BEGIN PGP PRIVATE KEY BLOCK-----", true),
    ] {
        let end = marker.replace("BEGIN", "END");
        let mut from = 0;
        while let Some(rest) = data.get(from..) {
            let Some(start) = find(rest, marker.as_bytes()) else {
                break;
            };
            let Some(tail) = rest.get(start..) else { break };
            let Some(stop) = find(tail, end.as_bytes()) else {
                break;
            };
            let finish = start.saturating_add(stop).saturating_add(end.len());
            if let Some(block) = rest.get(start..finish) {
                out.push((
                    from.saturating_add(start),
                    if is_secret {
                        Block::Secret(block)
                    } else {
                        Block::Public(block)
                    },
                ));
            }
            from = from.saturating_add(finish);
        }
    }
    out.sort_by_key(|(position, _)| *position);
    out.into_iter().map(|(_, block)| block).collect()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Generates a key. A version 4 key (the default) is by default Ed25519 to
/// certify and sign and Curve25519 ECDH to encrypt, the "Ed25519/X25519" keys
/// GnuPG, Sequoia, RNP and Autocrypt know; a version 6 key (RFC 9580) uses the
/// native Ed25519 and X25519 algorithms, which not every program reads yet,
/// and says that it reads AEAD encryption. Either is RSA or NIST P-256,
/// P-384 or P-521 for both parts when `request` asks.
pub(crate) fn generate(request: &Generate<'_>, now: i64) -> Result<KeyMaterial, CryptoError> {
    let (name, address) = crate::check_identity(request.name, request.address)?;
    let user_id = if name.is_empty() {
        format!("<{address}>")
    } else {
        format!("{name} <{address}>")
    };
    let created = timestamp(now)?;
    let v6 = request.version == OpenPgpVersion::V6;
    let version = if v6 { KeyVersion::V6 } else { KeyVersion::V4 };
    let (primary_type, subkey_type) = match request.algorithm.unwrap_or(KeyAlgorithm::Curve25519) {
        KeyAlgorithm::Curve25519 if v6 => (KeyType::Ed25519, KeyType::X25519),
        KeyAlgorithm::Curve25519 => (
            KeyType::Ed25519Legacy,
            KeyType::ECDH(ECCCurve::Curve25519Legacy),
        ),
        KeyAlgorithm::Rsa3072 => (KeyType::Rsa(3072), KeyType::Rsa(3072)),
        KeyAlgorithm::Rsa4096 => (KeyType::Rsa(4096), KeyType::Rsa(4096)),
        KeyAlgorithm::P256 => (
            KeyType::ECDSA(ECCCurve::P256),
            KeyType::ECDH(ECCCurve::P256),
        ),
        KeyAlgorithm::P384 => (
            KeyType::ECDSA(ECCCurve::P384),
            KeyType::ECDH(ECCCurve::P384),
        ),
        KeyAlgorithm::P521 => (
            KeyType::ECDSA(ECCCurve::P521),
            KeyType::ECDH(ECCCurve::P521),
        ),
    };
    let lifetime = request
        .expires_in_days
        .map(|days| {
            days.checked_mul(86_400)
                .filter(|seconds| *seconds > 0)
                .ok_or_else(|| {
                    CryptoError::Malformed("the expiry is zero or too far away for OpenPGP".into())
                })
        })
        .transpose()?;
    let subkey = SubkeyParamsBuilder::default()
        .version(version)
        .key_type(subkey_type)
        .can_encrypt(EncryptionCaps::Communication)
        .created_at(created)
        .build()
        .map_err(|error| CryptoError::Failed(error.to_string()))?;
    let params = SecretKeyParamsBuilder::default()
        .version(version)
        .key_type(primary_type)
        .can_certify(true)
        .can_sign(true)
        .created_at(created)
        .feature_seipd_v2(v6)
        .primary_user_id(user_id)
        .preferred_symmetric_algorithms(
            [
                SymmetricKeyAlgorithm::AES256,
                SymmetricKeyAlgorithm::AES192,
                SymmetricKeyAlgorithm::AES128,
            ]
            .into_iter()
            .collect(),
        )
        .preferred_hash_algorithms(
            [
                HashAlgorithm::Sha256,
                HashAlgorithm::Sha384,
                HashAlgorithm::Sha512,
                HashAlgorithm::Sha224,
            ]
            .into_iter()
            .collect(),
        )
        .preferred_compression_algorithms(
            [CompressionAlgorithm::ZLIB, CompressionAlgorithm::ZIP]
                .into_iter()
                .collect(),
        )
        .preferred_aead_algorithms(if v6 {
            [
                (SymmetricKeyAlgorithm::AES256, AeadAlgorithm::Ocb),
                (SymmetricKeyAlgorithm::AES128, AeadAlgorithm::Ocb),
            ]
            .into_iter()
            .collect()
        } else {
            Default::default()
        })
        .subkey(subkey)
        .build()
        .map_err(|error| CryptoError::Failed(error.to_string()))?;
    let mut secret = params
        .generate(rand::rngs::OsRng)
        .map_err(|error| CryptoError::Failed(error.to_string()))?;
    if let Some(lifetime) = lifetime {
        let public = lifecycle::redate(
            secret.to_public_key(),
            &secret.primary_key,
            Some(now.saturating_add(i64::from(lifetime))),
            now,
        )?;
        secret = lifecycle::with_public(secret, &public)?;
    }
    let public = secret.to_public_key();
    let armored = secret
        .to_armored_string(armor_options())
        .map_err(malformed)?;
    material(&public, Some(armored))
}

/// The armored form of a public key.
pub(crate) fn export(public: &[u8]) -> Result<String, CryptoError> {
    let key = parse_public(public)?;
    key.to_armored_string(armor_options()).map_err(malformed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_address_in_user_ids() {
        assert_eq!(
            user_id_address("Alice <Alice@Example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(user_id_address("<a@b.c>").as_deref(), Some("a@b.c"));
        assert_eq!(user_id_address("a@b.c").as_deref(), Some("a@b.c"));
        assert_eq!(user_id_address("Alice (work)"), None);
    }
}
