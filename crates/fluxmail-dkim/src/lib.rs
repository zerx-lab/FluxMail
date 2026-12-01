//! Verifies the DKIM signature required by RFC 8058 on the original message.

mod canon;
mod dns;

use std::{cell::OnceCell, collections::HashMap, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::{Clock, ListVerifier, RemoteError};
use ring::signature::{ED25519, UnparsedPublicKey};
use rsa::{
    Pkcs1v15Sign, RsaPublicKey, pkcs1::DecodeRsaPublicKey, pkcs8::DecodePublicKey,
    traits::PublicKeyParts,
};
use sha2::Sha256;

use canon::{Canonicalization, Header, Message};
use dns::Dns;

const LIST: &str = "List-Unsubscribe";
const POST: &str = "List-Unsubscribe-Post";
// Bound DNS work on messages with many signatures.
const MAX_LOOKUPS: usize = 4;
const MAX_CANDIDATES: usize = 16;

/// Checks list header coverage against a DKIM public key discovered through DNS.
pub struct DkimListVerifier {
    clock: Arc<dyn Clock>,
    dns: Dns,
}

impl DkimListVerifier {
    /// Creates a verifier using the public DNS-over-HTTPS resolver used for discovery.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            dns: Dns::new(),
        }
    }
}

impl ListVerifier for DkimListVerifier {
    fn permits_one_click(&self, raw: &[u8]) -> Result<bool, RemoteError> {
        verify(
            raw,
            u64::try_from(self.clock.now()).unwrap_or_default(),
            |name| self.dns.txt(name),
        )
    }
}

fn verify(
    raw: &[u8],
    now: u64,
    txt: impl Fn(&str) -> Result<Vec<String>, RemoteError>,
) -> Result<bool, RemoteError> {
    let Some(message) = Message::parse(raw) else {
        return Ok(false);
    };
    // RFC 8058 allows one of each. Reject duplicates even if oversigned,
    // because readers can otherwise disagree on which target to use.
    if ["From", LIST, POST].iter().any(|name| {
        message
            .headers
            .iter()
            .filter(|field| field.is(name))
            .count()
            != 1
    }) {
        return Ok(false);
    }
    let mut keys = HashMap::new();
    let mut first_error = None;
    let mut candidates = 0;
    let simple_body = OnceCell::new();
    let relaxed_body = OnceCell::new();
    for (index, field) in message.headers.iter().enumerate() {
        if !field.is("DKIM-Signature") {
            continue;
        }
        let Some(signature) = Signature::parse(field, now) else {
            continue;
        };
        if candidates == MAX_CANDIDATES {
            break;
        }
        candidates += 1;
        let body_hash = match signature.length {
            Some(length) => canon::body_hash(message.body, signature.body_canon, Some(length)),
            None => {
                let cache = match signature.body_canon {
                    Canonicalization::Simple => &simple_body,
                    Canonicalization::Relaxed => &relaxed_body,
                };
                *cache.get_or_init(|| canon::body_hash(message.body, signature.body_canon, None))
            }
        };
        let Some(digest) = body_hash else {
            continue;
        };
        if digest != signature.body_hash {
            continue;
        }
        let query = format!("{}._domainkey.{}.", signature.selector, signature.domain);
        if query.len() > 254 || (keys.len() == MAX_LOOKUPS && !keys.contains_key(&query)) {
            continue;
        }
        let answer = keys.entry(query).or_insert_with_key(|query| txt(query));
        match answer {
            Ok(records) => {
                // A selector's DKIM TXT record must be unique (RFC 6376 §3.6.2.2).
                if let [record] = records.as_slice()
                    && signature.verify_key(
                        record,
                        canon::header_hash(&message.headers, index, &signature),
                    )
                {
                    return Ok(true);
                }
            }
            Err(error) => {
                first_error.get_or_insert_with(|| error.clone());
            }
        }
    }
    first_error.map_or(Ok(false), Err)
}

#[derive(Clone, Copy)]
enum Algorithm {
    Rsa,
    Ed25519,
}

struct Signature<'a> {
    algorithm: Algorithm,
    domain: &'a str,
    selector: &'a str,
    identity_domain: &'a str,
    signed: Vec<&'a str>,
    header_canon: Canonicalization,
    body_canon: Canonicalization,
    length: Option<u64>,
    body_hash: [u8; 32],
    signature: Vec<u8>,
    // Offsets within the DKIM field's raw value. RFC 6376 §3.7 hashes the
    // DKIM field itself with every byte of the b= value removed.
    b_start: usize,
    b_end: usize,
}

impl<'a> Signature<'a> {
    fn parse(field: &Header<'a>, now: u64) -> Option<Self> {
        let tags = tags(field.value)?;
        if get(&tags, "v")? != "1" {
            return None;
        }
        let algorithm = match get(&tags, "a")? {
            "rsa-sha256" => Algorithm::Rsa,
            "ed25519-sha256" => Algorithm::Ed25519,
            _ => return None,
        };
        let domain = get(&tags, "d").filter(|domain| dns_name(domain))?;
        let selector = get(&tags, "s").filter(|selector| dns_name(selector))?;
        let identity_domain = match get(&tags, "i") {
            Some(identity) => {
                let (local, host) = identity.rsplit_once('@')?;
                if !valid_local(local) || !dns_name(host) || !same_or_subdomain(host, domain) {
                    return None;
                }
                host
            }
            None => domain,
        };
        let signed: Vec<_> = get(&tags, "h")?.split(':').map(trim_fws).collect();
        if !signed
            .iter()
            .all(|name| canon::valid_field_name(name.as_bytes()))
            || !["From", LIST, POST]
                .iter()
                .all(|needed| signed.iter().any(|name| name.eq_ignore_ascii_case(needed)))
            || get(&tags, "q").is_some_and(|methods| !contains(methods, "dns/txt"))
        {
            return None;
        }
        let canon = get(&tags, "c").unwrap_or("simple");
        let (header_canon, body_canon) = canon.split_once('/').unwrap_or((canon, "simple"));
        let timestamp = number(&tags, "t")?;
        let expiration = number(&tags, "x")?;
        if timestamp.is_some_and(|time| time > now.saturating_add(300))
            || expiration
                .is_some_and(|time| time <= now || timestamp.is_some_and(|start| start >= time))
        {
            return None;
        }
        let b = tags.get("b")?;
        let signature = decode(b.value)?;
        let valid_length = match algorithm {
            Algorithm::Rsa => (128..=512).contains(&signature.len()),
            Algorithm::Ed25519 => signature.len() == 64,
        };
        if !valid_length {
            return None;
        }
        Some(Self {
            algorithm,
            domain,
            selector,
            identity_domain,
            signed,
            header_canon: Canonicalization::parse(header_canon)?,
            body_canon: Canonicalization::parse(body_canon)?,
            length: number(&tags, "l")?,
            body_hash: decode(get(&tags, "bh")?)?.try_into().ok()?,
            signature,
            b_start: b.start,
            b_end: b.end,
        })
    }

    fn verify_key(&self, txt: &str, digest: [u8; 32]) -> bool {
        let Some(key) = tags(txt.as_bytes()) else {
            return false;
        };
        if key.get("v").is_some_and(|version| {
            version.value != "DKIM1" || key.values().any(|tag| tag.start < version.start)
        }) || get(&key, "h").is_some_and(|hashes| !contains(hashes, "sha256"))
            || get(&key, "s")
                .is_some_and(|services| !contains(services, "*") && !contains(services, "email"))
            || get(&key, "t").is_some_and(|flags| contains(flags, "s"))
                && !self.identity_domain.eq_ignore_ascii_case(self.domain)
        {
            return false;
        }
        let Some(public) = get(&key, "p").and_then(decode) else {
            return false;
        };
        match (self.algorithm, get(&key, "k").unwrap_or("rsa")) {
            (Algorithm::Ed25519, "ed25519") => UnparsedPublicKey::new(&ED25519, public)
                .verify(&digest, &self.signature)
                .is_ok(),
            (Algorithm::Rsa, "rsa") => RsaPublicKey::from_public_key_der(&public)
                .or_else(|_| RsaPublicKey::from_pkcs1_der(&public))
                .is_ok_and(|key| {
                    key.n().bits() >= 1024
                        && key
                            .verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &self.signature)
                            .is_ok()
                }),
            _ => false,
        }
    }
}

struct Tag<'a> {
    value: &'a str,
    start: usize,
    end: usize,
}

type Tags<'a> = HashMap<&'a str, Tag<'a>>;

/// Parses the RFC 6376 tag-list without losing raw offsets or accepting duplicates.
fn tags(raw: &[u8]) -> Option<Tags<'_>> {
    let input = std::str::from_utf8(raw).ok()?;
    let mut offset = 0;
    let mut output = HashMap::new();
    let mut items = input.split(';').peekable();
    while let Some(item) = items.next() {
        if items.peek().is_none() && trim_fws(item).is_empty() {
            break;
        }
        let (name, value) = item.split_once('=')?;
        let name = trim_fws(name);
        let mut chars = name.bytes();
        if !chars.next()?.is_ascii_alphabetic()
            || !chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return None;
        }
        let end = offset + item.len();
        let tag = Tag {
            value: trim_fws(value),
            start: end - value.len(),
            end,
        };
        if output.insert(name, tag).is_some() {
            return None;
        }
        offset = end + 1;
    }
    Some(output)
}

fn trim_fws(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn get<'a>(tags: &Tags<'a>, name: &str) -> Option<&'a str> {
    tags.get(name).map(|tag| tag.value)
}

fn contains(list: &str, wanted: &str) -> bool {
    list.split(':').any(|item| trim_fws(item) == wanted)
}

fn number(tags: &Tags<'_>, name: &str) -> Option<Option<u64>> {
    match get(tags, name) {
        Some(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(Some(value.parse().ok()?))
        }
        Some(_) => None,
        None => Some(None),
    }
}

fn decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<_> = input
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    (!bytes.is_empty()).then_some(())?;
    STANDARD.decode(bytes).ok()
}

fn dns_name(name: &str) -> bool {
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn same_or_subdomain(host: &str, domain: &str) -> bool {
    if host.eq_ignore_ascii_case(domain) {
        return true;
    }
    let suffix = host.len().saturating_sub(domain.len());
    host.get(suffix..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(domain))
        && host
            .get(..suffix)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn valid_local(local: &str) -> bool {
    // The i= local-part uses DKIM quoted-printable (RFC 6376 §3.5).
    let mut bytes = local.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'=' if bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit())
                && bytes.next().is_some_and(|byte| byte.is_ascii_hexdigit()) => {}
            b'=' | b'@' => return false,
            byte if byte.is_ascii_graphic() => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests;
