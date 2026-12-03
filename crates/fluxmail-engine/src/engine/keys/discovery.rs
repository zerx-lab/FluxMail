//! OpenPGP key discovery for an address: the address's Web Key Directory
//! (draft-koch-openpgp-webkey-service), then the keys.openpgp.org keyserver.
//!
//! The answers come from strangers. [`Crypto::discovered_keys`] keeps only
//! the keys that name the address and can encrypt; nothing is stored until
//! the person imports a key, and an imported key is not verified.

use fluxmail_proto::{CryptoScheme, EmailAddress, KeyOrigin};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha1::{Digest, Sha1};

use super::Engine;
use crate::shared::Shared;
use crate::{CryptoError, Error, KeyMaterial, RemoteErrorKind};

/// The keyserver's lookup by address (Verifying Keyserver, `vks/v1`): it
/// serves only keys whose owner confirmed the address.
const KEYSERVER: &str = "https://keys.openpgp.org/vks/v1/by-email/";
/// A key with many certifications is tens of kilobytes; a larger answer is
/// not a key.
const MAX_ANSWER: usize = 1024 * 1024;
/// What stays as it is in a URL component: the unreserved characters.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
/// The z-base-32 alphabet (Zimmermann et al., "Human-oriented base-32
/// encoding"), the one the Web Key Directory hashes use.
const ZBASE32: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";

/// A key a lookup found, and where.
pub(super) struct Found {
    /// [`KeyOrigin::Wkd`] or [`KeyOrigin::Keyserver`].
    pub(super) origin: KeyOrigin,
    pub(super) key: KeyMaterial,
}

/// The keys of the first source that has any for `address`: the domain's
/// directory (the advanced method, at `openpgpkey.<domain>`, then the direct
/// one at the domain itself), then the keyserver. A source that has no
/// qualifying key is skipped; `Err` only when no source could be reached at
/// all.
pub(super) fn lookup(shared: &Shared, address: &EmailAddress) -> Result<Vec<Found>, Error> {
    let mut answered = false;
    let mut unreachable = None;
    for (origin, url) in sources(address.as_str()) {
        let body = match shared.certificates.get(&url) {
            Ok(body) => body,
            Err(error) => {
                log::debug!("key discovery: no answer from a {origin:?} source: {error}");
                if error.kind == RemoteErrorKind::Unreachable {
                    unreachable.get_or_insert(error);
                } else {
                    answered = true;
                }
                continue;
            }
        };
        answered = true;
        if body.len() > MAX_ANSWER {
            log::debug!("key discovery: a {origin:?} source answered more than a key holds");
            continue;
        }
        match shared.crypto.discovered_keys(&body, address.as_str()) {
            Ok(keys) if !keys.is_empty() => {
                return Ok(keys.into_iter().map(|key| Found { origin, key }).collect());
            }
            Ok(_) => log::debug!("key discovery: no usable key from a {origin:?} source"),
            Err(error) => log::debug!("key discovery: a {origin:?} source sent no key: {error}"),
        }
    }
    match unreachable {
        Some(error) if !answered => Err(error.into()),
        _ => Ok(Vec::new()),
    }
}

/// Stores the key `address`'s lookup finds with `fingerprint`, unverified,
/// with the origin of the source that served it. A key the person chose
/// (imported or generated) stays as it is; a key learned by itself is
/// refreshed and keeps its origin.
pub(super) fn import(
    engine: &Engine,
    address: &EmailAddress,
    fingerprint: &str,
) -> Result<(), Error> {
    let wanted: String = fingerprint
        .split_whitespace()
        .collect::<String>()
        .to_ascii_uppercase();
    let found = lookup(&engine.shared, address)?
        .into_iter()
        .find(|found| found.key.fingerprint == wanted)
        .ok_or_else(|| {
            CryptoError::Unusable(format!(
                "no key with the fingerprint {wanted} was found for {address}",
                address = address.as_str()
            ))
        })?;
    let held = engine
        .shared
        .lock()?
        .key_by_fingerprint(CryptoScheme::OpenPgp, &wanted)?;
    let origin = match held {
        Some(held) if !held.info.origin.is_discovered() => return Ok(()),
        Some(held) => held.info.origin,
        None => found.origin,
    };
    engine.keep_keys(vec![found.key], None, origin)
}

/// Where to look for `address`, in order.
fn sources(address: &str) -> Vec<(KeyOrigin, String)> {
    let mut sources = Vec::new();
    if let Some((local, domain)) = address.rsplit_once('@')
        && is_plain_domain(domain)
    {
        // The hash is of the lowercase local part; `l` names it as written.
        let hash = zbase32(&Sha1::digest(local.to_lowercase().as_bytes()));
        let written = utf8_percent_encode(local, COMPONENT);
        sources.push((
            KeyOrigin::Wkd,
            format!(
                "https://openpgpkey.{domain}/.well-known/openpgpkey/{domain}/hu/{hash}?l={written}"
            ),
        ));
        sources.push((
            KeyOrigin::Wkd,
            format!("https://{domain}/.well-known/openpgpkey/hu/{hash}?l={written}"),
        ));
    }
    sources.push((
        KeyOrigin::Keyserver,
        format!("{KEYSERVER}{}", utf8_percent_encode(address, COMPONENT)),
    ));
    sources
}

/// An ASCII host name, safe to put in a URL: letters, digits, hyphens and
/// dots. A domain in Unicode would need IDNA; its directory is not asked.
fn is_plain_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
}

/// z-base-32, without padding: five bits per character, the last group
/// filled with zero bits.
fn zbase32(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().saturating_mul(8).div_ceil(5));
    let mut buffer = 0usize;
    let mut bits = 0u32;
    let mut push = |index: usize| {
        if let Some(&symbol) = ZBASE32.get(index & 31) {
            out.push(char::from(symbol));
        }
    };
    for &byte in data {
        buffer = (buffer << 8) | usize::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            push(buffer >> bits);
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        push(buffer << (5 - bits));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zbase32_matches_the_published_vectors() {
        assert_eq!(zbase32(&[]), "");
        assert_eq!(zbase32(&[0x00]), "yy");
        assert_eq!(zbase32(&[0xff]), "9h");
        assert_eq!(zbase32(&[0xf0, 0xbf, 0xc7]), "6n9hq");
        assert_eq!(zbase32(&[0xd4, 0x7a, 0x04]), "4t7ye");
        assert_eq!(zbase32(&[0x00; 5]), "yyyyyyyy");
        assert_eq!(zbase32(b"hello"), "pb1sa5dx");
    }

    #[test]
    fn the_hash_of_a_local_part_is_the_one_the_draft_gives() {
        // draft-koch-openpgp-webkey-service, section 3.1.
        let urls = sources("Joe.Doe@example.org");
        assert_eq!(
            urls,
            [
                (
                    KeyOrigin::Wkd,
                    "https://openpgpkey.example.org/.well-known/openpgpkey/example.org/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe".to_owned()
                ),
                (
                    KeyOrigin::Wkd,
                    "https://example.org/.well-known/openpgpkey/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe".to_owned()
                ),
                (
                    KeyOrigin::Keyserver,
                    "https://keys.openpgp.org/vks/v1/by-email/Joe.Doe%40example.org".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn a_local_part_is_escaped_in_the_query() {
        let urls = sources("a+b&c@example.org");
        assert!(
            urls.first()
                .is_some_and(|(_, url)| url.ends_with("?l=a%2Bb%26c"))
        );
    }

    #[test]
    fn a_domain_outside_ascii_is_left_to_the_keyserver() {
        let urls = sources("anna@bücher.example");
        assert_eq!(urls.len(), 1);
        assert_eq!(
            urls.first().map(|(origin, _)| *origin),
            Some(KeyOrigin::Keyserver)
        );
    }
}
