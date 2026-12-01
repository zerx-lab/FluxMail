//! Autocrypt Level 1: the `Autocrypt:` header that carries a sender's
//! OpenPGP key with its address (<https://autocrypt.org/level1.html>).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{AutocryptHeader, CryptoError, KeyMaterial};
use pgp::composed::{SignedKeyDetails, SignedPublicKey};
use pgp::ser::Serialize;

use super::keys::{
    EncryptionTarget, encryption_target, malformed, material, parse_public, user_id_address,
};

/// Base64 characters per folded header line.
const LINE: usize = 72;

/// The key reduced to what the standard asks for: the primary key, the user
/// ids carrying `address` (the first user id when none does) and the
/// encryption subkey, each with its signatures.
fn minimal(key: &SignedPublicKey, address: &str, now: i64) -> Result<SignedPublicKey, CryptoError> {
    let target = encryption_target(key, now).ok_or_else(|| {
        CryptoError::Unusable(
            "the key cannot encrypt: it has no encryption subkey, or is expired or revoked".into(),
        )
    })?;
    let mut users: Vec<_> = key
        .details
        .users
        .iter()
        .filter(|user| {
            user.id
                .as_str()
                .and_then(user_id_address)
                .is_some_and(|found| found == address)
        })
        .cloned()
        .collect();
    if users.is_empty() {
        users.extend(key.details.users.first().cloned());
    }
    let details = SignedKeyDetails::new(
        key.details.revocation_signatures.clone(),
        key.details.direct_signatures.clone(),
        users,
        Vec::new(),
    );
    let subkeys = match target {
        EncryptionTarget::Subkey(subkey) => vec![subkey.clone()],
        EncryptionTarget::Primary(_) => Vec::new(),
    };
    Ok(SignedPublicKey::new(
        key.primary_key.clone(),
        details,
        subkeys,
    ))
}

/// The value of an `Autocrypt:` header for `address`, ready to put after
/// `Autocrypt:`: the attributes in the order the standard lists them, the
/// key folded at [`LINE`] characters with a leading space per line.
pub(crate) fn header(
    address: &str,
    public: &[u8],
    prefer_encrypt: bool,
    now: i64,
) -> Result<String, CryptoError> {
    let address = address.trim().to_lowercase();
    if !address.contains('@') || address.contains([';', ' ', '\r', '\n']) {
        return Err(CryptoError::Malformed(format!(
            "`{address}` is not an address"
        )));
    }
    let key = minimal(&parse_public(public)?, &address, now)?;
    let data = STANDARD.encode(key.to_bytes().map_err(malformed)?);
    let mut value = format!("addr={address};");
    if prefer_encrypt {
        value.push_str(" prefer-encrypt=mutual;");
    }
    value.push_str(" keydata=");
    let mut rest = data.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at_checked(LINE).unwrap_or((rest, ""));
        value.push_str("\r\n ");
        value.push_str(line);
        rest = tail;
    }
    Ok(value)
}

/// Reads a received header value. The key must verify and be able to
/// encrypt at `now`. A key that carries no user id for `addr` is accepted:
/// the header vouches for the pair, and the caller checks `addr` against the
/// message's `From`.
pub(crate) fn parse(value: &str, now: i64) -> Result<AutocryptHeader, CryptoError> {
    let mut address: Option<String> = None;
    let mut prefer_encrypt = false;
    let mut keydata: Option<String> = None;
    for attribute in value.split(';') {
        let attribute = attribute.trim();
        if attribute.is_empty() {
            continue;
        }
        let Some((name, text)) = attribute.split_once('=') else {
            return Err(CryptoError::Malformed(format!(
                "the attribute `{attribute}` has no value"
            )));
        };
        let text = text.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "addr" => address = Some(text.to_lowercase()),
            "prefer-encrypt" => prefer_encrypt = text.eq_ignore_ascii_case("mutual"),
            "keydata" => keydata = Some(text.split_whitespace().collect()),
            // Attributes starting with an underscore are non-critical; any
            // other unknown one makes the whole header unusable.
            other if other.starts_with('_') => {}
            other => {
                return Err(CryptoError::Unsupported(format!(
                    "the critical attribute `{other}`"
                )));
            }
        }
    }
    let address = address
        .filter(|address| address.contains('@'))
        .ok_or_else(|| CryptoError::Malformed("the header has no `addr`".into()))?;
    let keydata =
        keydata.ok_or_else(|| CryptoError::Malformed("the header has no `keydata`".into()))?;
    let data = STANDARD.decode(keydata).map_err(malformed)?;
    let key = parse_public(&data)?;
    if encryption_target(&key, now).is_none() {
        return Err(CryptoError::Unusable(
            "the key cannot encrypt: it has no encryption subkey, or is expired or revoked".into(),
        ));
    }
    let mut key: KeyMaterial = material(&key, None)?;
    if !key.addresses.contains(&address) {
        key.addresses.push(address.clone());
    }
    Ok(AutocryptHeader {
        address,
        prefer_encrypt,
        key,
    })
}
