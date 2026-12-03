//! What happens to an OpenPGP key after it is made: it is revoked, given
//! another lifetime, and the stored secret part follows both.
//!
//! A key's state lives in its self-signatures. Revoking adds a revocation
//! signature; dating a key makes the signatures that state its properties
//! again, with a `KeyExpirationTime` (a version 4 key states it in the
//! certification of its user ids, a version 6 key in its direct-key
//! signature; both are written). The secret part keeps its own copy of the
//! signatures: [`with_public`] carries the public key's over, so a secret
//! part that is protected by a passphrase is brought up to date without it.

use fluxmail_engine::{CryptoError, KeyMaterial, Revoke};
use fluxmail_proto::KeyRevocationReason;
use pgp::bytes::Bytes;
use pgp::composed::{SignedPublicKey, SignedPublicSubKey, SignedSecretKey, SignedSecretSubKey};
use pgp::packet::{
    RevocationCode, SecretKey, Signature, SignatureConfig, SignatureType, Subpacket, SubpacketData,
};
use pgp::types::{KeyDetails, KeyVersion, Password, Tag, Timestamp};

use super::keys::{
    armor_options, fingerprint_hex, malformed, material, parse_public, parse_secret, seconds,
    timestamp,
};

fn failed(error: pgp::errors::Error) -> CryptoError {
    CryptoError::Failed(error.to_string())
}

/// A signature of `signer`, not yet made: of the given type, dated `now`,
/// with the issuer named and `extra` subpackets.
fn fresh_config(
    signer: &SecretKey,
    typ: SignatureType,
    now: i64,
    extra: Vec<Subpacket>,
) -> Result<SignatureConfig, CryptoError> {
    let mut config = SignatureConfig::from_key(rand::rngs::OsRng, signer, typ).map_err(failed)?;
    config.hashed_subpackets = vec![
        Subpacket::regular(SubpacketData::SignatureCreationTime(timestamp(now)?))
            .map_err(failed)?,
        Subpacket::regular(SubpacketData::IssuerFingerprint(signer.fingerprint()))
            .map_err(failed)?,
    ];
    config.hashed_subpackets.extend(extra);
    if signer.version() <= KeyVersion::V4 {
        config.unhashed_subpackets = vec![
            Subpacket::regular(SubpacketData::IssuerKeyId(signer.legacy_key_id()))
                .map_err(failed)?,
        ];
    }
    Ok(config)
}

/// The secret key `secret` (any protection) and the public key `public` are
/// the same key.
fn check_pair(secret: &SignedSecretKey, public: &SignedPublicKey) -> Result<(), CryptoError> {
    if secret.primary_key.fingerprint() == public.primary_key.fingerprint() {
        Ok(())
    } else {
        Err(CryptoError::Malformed(
            "the secret key is not the secret part of the public key".into(),
        ))
    }
}

/// A secret key that signs: armored and without protection.
fn unprotected_secret(secret: &str) -> Result<SignedSecretKey, CryptoError> {
    let key = parse_secret(secret)?;
    if key.primary_key.secret_params().is_encrypted() {
        return Err(CryptoError::PassphraseRequired);
    }
    Ok(key)
}

/// A stored secret key, armored, with whatever protection it has.
fn stored_secret(secret: &str) -> Result<SignedSecretKey, CryptoError> {
    use pgp::composed::Deserializable;
    SignedSecretKey::from_reader_single(std::io::Cursor::new(secret.as_bytes()))
        .map(|(key, _)| key)
        .map_err(malformed)
}

/// `public` with the secret part `secret` brought up to date with it, for
/// the engine's key material.
fn with_secret(public: &SignedPublicKey, secret: &str) -> Result<KeyMaterial, CryptoError> {
    let stored = with_public(stored_secret(secret)?, public)?
        .to_armored_string(armor_options())
        .map_err(malformed)?;
    material(public, Some(stored))
}

/// The secret key `secret` with the self-signatures of `public`: the
/// signatures of its primary key, user ids and subkeys, and its subkeys that
/// `public` has, each kept with its secret material (protected or not).
pub(crate) fn with_public(
    secret: SignedSecretKey,
    public: &SignedPublicKey,
) -> Result<SignedSecretKey, CryptoError> {
    check_pair(&secret, public)?;
    let SignedSecretKey {
        primary_key,
        secret_subkeys,
        ..
    } = secret;
    let mut secret_fingerprints = Vec::new();
    let secret_subkeys: Vec<SignedSecretSubKey> = secret_subkeys
        .into_iter()
        .filter_map(|subkey| {
            let fingerprint = subkey.key.fingerprint();
            let bound = public
                .public_subkeys
                .iter()
                .find(|known| known.key.fingerprint() == fingerprint)?;
            secret_fingerprints.push(fingerprint);
            Some(SignedSecretSubKey::new(
                subkey.key,
                bound.signatures.clone(),
            ))
        })
        .collect();
    let public_subkeys: Vec<SignedPublicSubKey> = public
        .public_subkeys
        .iter()
        .filter(|subkey| !secret_fingerprints.contains(&subkey.key.fingerprint()))
        .cloned()
        .collect();
    Ok(SignedSecretKey::new(
        primary_key,
        public.details.clone(),
        public_subkeys,
        secret_subkeys,
    ))
}

/// [`with_public`] for a stored secret key (armored, with any protection)
/// and a public key (binary): the armored secret key.
pub(crate) fn update_secret(secret: &str, public: &[u8]) -> Result<String, CryptoError> {
    let public = parse_public(public)?;
    with_public(stored_secret(secret)?, &public)?
        .to_armored_string(armor_options())
        .map_err(malformed)
}

fn reason_code(reason: KeyRevocationReason) -> RevocationCode {
    match reason {
        KeyRevocationReason::Unspecified => RevocationCode::NoReason,
        KeyRevocationReason::Superseded => RevocationCode::KeySuperseded,
        KeyRevocationReason::Compromised => RevocationCode::KeyCompromised,
        KeyRevocationReason::Retired => RevocationCode::KeyRetired,
    }
}

/// The key as it is after `revoke.reason`: a key revocation signature,
/// made by the primary key `secret` holds unprotected, dated `now`.
pub(crate) fn revoke(
    public: &[u8],
    secret: &str,
    revoke: &Revoke<'_>,
    now: i64,
) -> Result<KeyMaterial, CryptoError> {
    let signing = unprotected_secret(secret)?;
    let mut key = parse_public(public)?;
    check_pair(&signing, &key)?;
    if !key.details.revocation_signatures.is_empty() {
        return Err(CryptoError::Unusable("the key is already revoked".into()));
    }
    let reason = Subpacket::regular(SubpacketData::RevocationReason(
        reason_code(revoke.reason),
        Bytes::copy_from_slice(revoke.description.trim().as_bytes()),
    ))
    .map_err(failed)?;
    let config = fresh_config(
        &signing.primary_key,
        SignatureType::KeyRevocation,
        now,
        vec![reason],
    )?;
    let signature = config
        .sign_key(
            &signing.primary_key,
            &Password::empty(),
            signing.primary_key.public_key(),
        )
        .map_err(failed)?;
    key.details.revocation_signatures.push(signature);
    with_secret(&key, secret)
}

/// Whether the self-signature `signature` states key properties: the
/// signatures [`redate`] makes again.
fn states_properties(signature: &Signature) -> bool {
    matches!(
        signature.typ(),
        Some(
            SignatureType::Key
                | SignatureType::CertGeneric
                | SignatureType::CertPersona
                | SignatureType::CertCasual
                | SignatureType::CertPositive
                | SignatureType::SubkeyBinding
        )
    )
}

/// The configuration of `old` made again: the same subpackets, dated `now`,
/// with `lifetime` (seconds from the creation of the key the signature is
/// for) in place of the lifetime it stated.
fn restated(
    old: &Signature,
    signer: &SecretKey,
    lifetime: Option<u32>,
    now: i64,
) -> Result<SignatureConfig, CryptoError> {
    let Some(old_config) = old.config() else {
        return Err(CryptoError::Unsupported(
            "a self-signature in an obsolete format".into(),
        ));
    };
    let mut extra: Vec<Subpacket> = old_config
        .hashed_subpackets()
        .filter(|subpacket| {
            !matches!(
                subpacket.data,
                SubpacketData::SignatureCreationTime(_)
                    | SubpacketData::SignatureExpirationTime(_)
                    | SubpacketData::KeyExpirationTime(_)
                    | SubpacketData::IssuerFingerprint(_)
                    | SubpacketData::IssuerKeyId(_)
            )
        })
        .cloned()
        .collect();
    if let Some(lifetime) = lifetime {
        extra.push(
            Subpacket::regular(SubpacketData::KeyExpirationTime(
                pgp::types::Duration::from_secs(lifetime),
            ))
            .map_err(failed)?,
        );
    }
    let mut config = fresh_config(signer, old_config.typ(), now, extra)?;
    config.unhashed_subpackets.extend(
        old_config
            .unhashed_subpackets()
            .filter(|subpacket| !matches!(subpacket.data, SubpacketData::IssuerKeyId(_)))
            .cloned(),
    );
    Ok(config)
}

/// When a component made at `created` is to expire at `target`, as the
/// seconds from its creation a signature states.
fn lifetime(created: Timestamp, target: Option<i64>) -> Result<Option<u32>, CryptoError> {
    target
        .map(|target| {
            u32::try_from(target.saturating_sub(seconds(created)))
                .ok()
                .filter(|lifetime| *lifetime > 0)
                .ok_or_else(|| {
                    CryptoError::Malformed(
                        "the expiry is not after the creation of the key, or too far away for OpenPGP"
                            .into(),
                    )
                })
        })
        .transpose()
}

/// `key` with its self-signatures made again by `signer` (its primary key,
/// unprotected), dated `now`, so that the key expires at `target` (seconds
/// since the Unix epoch), or never. A subkey expires at the same moment as
/// the key.
pub(crate) fn redate(
    key: SignedPublicKey,
    signer: &SecretKey,
    target: Option<i64>,
    now: i64,
) -> Result<SignedPublicKey, CryptoError> {
    let SignedPublicKey {
        primary_key,
        mut details,
        mut public_subkeys,
    } = key;
    let password = Password::empty();
    let public = signer.public_key();
    let primary_lifetime = lifetime(primary_key.created_at(), target)?;
    for signature in details
        .direct_signatures
        .iter_mut()
        .filter(|signature| states_properties(signature))
    {
        *signature = restated(signature, signer, primary_lifetime, now)?
            .sign_key(signer, &password, public)
            .map_err(failed)?;
    }
    for user in &mut details.users {
        for signature in user
            .signatures
            .iter_mut()
            .filter(|signature| states_properties(signature))
        {
            *signature = restated(signature, signer, primary_lifetime, now)?
                .sign_certification(signer, public, &password, Tag::UserId, &user.id)
                .map_err(failed)?;
        }
    }
    for subkey in &mut public_subkeys {
        let subkey_lifetime = lifetime(subkey.key.created_at(), target)?;
        for signature in subkey
            .signatures
            .iter_mut()
            .filter(|signature| signature.typ() == Some(SignatureType::SubkeyBinding))
        {
            *signature = restated(signature, signer, subkey_lifetime, now)?
                .sign_subkey_binding(signer, public, &password, &subkey.key)
                .map_err(failed)?;
        }
    }
    Ok(SignedPublicKey::new(primary_key, details, public_subkeys))
}

/// The seconds since the Unix epoch of `days` after `now`.
pub(crate) fn expiry_target(now: i64, days: u32) -> Result<i64, CryptoError> {
    i64::from(days)
        .checked_mul(86_400)
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| now.checked_add(seconds))
        .ok_or_else(|| {
            CryptoError::Malformed("the expiry is zero or too far away for OpenPGP".into())
        })
}

/// The key as it is once it expires `expires_in_days` after `now`, or never.
pub(crate) fn set_expiry(
    public: &[u8],
    secret: &str,
    expires_in_days: Option<u32>,
    now: i64,
) -> Result<KeyMaterial, CryptoError> {
    let signing = unprotected_secret(secret)?;
    let key = parse_public(public)?;
    check_pair(&signing, &key)?;
    if !key.details.revocation_signatures.is_empty() {
        return Err(CryptoError::Unusable(format!(
            "the key {} is revoked: its expiry cannot be changed",
            fingerprint_hex(&key.primary_key)
        )));
    }
    let target = expires_in_days
        .map(|days| expiry_target(now, days))
        .transpose()?;
    let key = redate(key, &signing.primary_key, target, now)?;
    with_secret(&key, secret)
}

/// The primary key of `public` and its revocation signature, armored.
pub(crate) fn revocation_certificate(public: &[u8]) -> Result<String, CryptoError> {
    let key = parse_public(public)?;
    if key.details.revocation_signatures.is_empty() {
        return Err(CryptoError::Unusable(format!(
            "the key {} is not revoked",
            fingerprint_hex(&key.primary_key)
        )));
    }
    let SignedPublicKey {
        primary_key,
        details,
        ..
    } = key;
    let details = pgp::composed::SignedKeyDetails::new(
        details.revocation_signatures,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    SignedPublicKey::new(primary_key, details, Vec::new())
        .to_armored_string(armor_options())
        .map_err(malformed)
}
