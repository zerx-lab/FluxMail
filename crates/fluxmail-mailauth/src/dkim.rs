//! DKIM (RFC 6376) with `rsa-sha256` and `ed25519-sha256` (RFC 8463):
//! checking the signatures of a message, signing one, and the tag-list and
//! key-record parsing ARC shares.

use std::{cell::OnceCell, collections::HashMap};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::{DkimSigner, MailAuthError, RemoteError};
use fluxmail_proto::{AuthVerdict, DkimAlgorithm, DkimPublication, DkimSignatureResult};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use rsa::{
    Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey,
    pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey},
    pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey},
    traits::PublicKeyParts,
};
use sha2::Sha256;

use crate::canon::{self, Canonicalization, Header, Message};
use crate::net::Dns;
use crate::received::Times;

/// Bound the work a message with many signatures can cause.
pub(crate) const MAX_SIGNATURES: usize = 16;
pub(crate) const MAX_LOOKUPS: usize = 8;
const MIN_RSA_BITS: usize = 1024;
/// Generated and imported RSA keys.
const RSA_BITS: usize = 2048;
const MAX_IMPORTED_RSA_BITS: usize = 4096;
const FOLD_AT: usize = 76;

/// Header fields a signature covers when present, in the order they are
/// listed. `From` is signed once more than it occurs, so that no second one
/// can be added.
const SIGNED_HEADERS: &[&str] = &[
    "from",
    "reply-to",
    "to",
    "cc",
    "subject",
    "date",
    "message-id",
    "in-reply-to",
    "references",
    "mime-version",
    "content-type",
    "content-transfer-encoding",
    "content-disposition",
    "content-id",
    "content-description",
    "autocrypt",
    "disposition-notification-to",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Algorithm {
    Rsa,
    Ed25519,
}

/// A signature or key that cannot count, and why. `error` is the failed
/// lookup behind a `TempError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) verdict: AuthVerdict,
    pub(crate) reason: String,
    pub(crate) error: Option<RemoteError>,
}

impl Refusal {
    pub(crate) fn new(verdict: AuthVerdict, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            reason: reason.into(),
            error: None,
        }
    }

    pub(crate) fn fail(reason: impl Into<String>) -> Self {
        Self::new(AuthVerdict::Fail, reason)
    }

    pub(crate) fn perm(reason: impl Into<String>) -> Self {
        Self::new(AuthVerdict::PermError, reason)
    }

    pub(crate) fn neutral(reason: impl Into<String>) -> Self {
        Self::new(AuthVerdict::Neutral, reason)
    }

    fn temp(error: RemoteError) -> Self {
        Self {
            verdict: AuthVerdict::TempError,
            reason: error.to_string(),
            error: Some(error),
        }
    }
}

/// The signing keys DNS holds, looked up once per name and capped.
pub(crate) struct Keys<'a> {
    dns: &'a dyn Dns,
    budget: usize,
    answers: HashMap<String, Result<Vec<String>, RemoteError>>,
}

impl<'a> Keys<'a> {
    pub(crate) fn new(dns: &'a dyn Dns, budget: usize) -> Self {
        Self {
            dns,
            budget,
            answers: HashMap::new(),
        }
    }

    /// The one key record at `<selector>._domainkey.<domain>`.
    pub(crate) fn record(&mut self, selector: &str, domain: &str) -> Result<String, Refusal> {
        let name = format!("{selector}._domainkey.{domain}.");
        if name.len() > 254 {
            return Err(Refusal::perm("the key name is too long"));
        }
        if !self.answers.contains_key(&name) {
            if self.answers.len() >= self.budget {
                // No lookup failed, so asking again changes nothing.
                return Err(Refusal::neutral("too many key lookups for one message"));
            }
            let answer = self.dns.txt(&name);
            self.answers.insert(name.clone(), answer);
        }
        match self.answers.get(&name) {
            Some(Ok(records)) => match records.as_slice() {
                [] => Err(Refusal::perm("no key record")),
                // A selector's DKIM TXT record must be unique (RFC 6376 §3.6.2.2).
                [record] => Ok(record.clone()),
                _ => Err(Refusal::perm("several key records")),
            },
            Some(Err(error)) => Err(Refusal::temp(error.clone())),
            None => Err(Refusal::perm("no key record")),
        }
    }
}

/// Which header field a signature came from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `DKIM-Signature`.
    Dkim,
    /// `ARC-Message-Signature` (RFC 8617): the DKIM tags without `v=`, and
    /// `i=` counts the ARC set.
    ArcMessage,
}

pub(crate) struct Signature<'a> {
    pub(crate) algorithm: Algorithm,
    pub(crate) domain: &'a str,
    pub(crate) selector: &'a str,
    pub(crate) identity_domain: &'a str,
    pub(crate) signed: Vec<&'a str>,
    pub(crate) header_canon: Canonicalization,
    pub(crate) body_canon: Canonicalization,
    pub(crate) length: Option<u64>,
    pub(crate) timestamp: Option<u64>,
    pub(crate) expiration: Option<u64>,
    pub(crate) body_hash: [u8; 32],
    pub(crate) signature: Vec<u8>,
    // Offsets within the signature field's raw value. RFC 6376 §3.7 hashes
    // the field itself with every byte of the b= value removed.
    pub(crate) b_start: usize,
    pub(crate) b_end: usize,
}

impl<'a> Signature<'a> {
    pub(crate) fn parse(field: &Header<'a>, kind: Kind) -> Result<Self, Refusal> {
        let tags = tags(field.value).ok_or_else(|| Refusal::perm("malformed tag list"))?;
        if kind == Kind::Dkim && get(&tags, "v") != Some("1") {
            return Err(Refusal::perm("unsupported DKIM version"));
        }
        let algorithm = match get(&tags, "a") {
            Some("rsa-sha256") => Algorithm::Rsa,
            Some("ed25519-sha256") => Algorithm::Ed25519,
            Some(other) => {
                return Err(Refusal::neutral(format!("unsupported algorithm {other}")));
            }
            None => return Err(Refusal::perm("no algorithm")),
        };
        let domain = get(&tags, "d")
            .filter(|domain| dns_name(domain))
            .ok_or_else(|| Refusal::perm("missing or invalid signing domain"))?;
        let selector = get(&tags, "s")
            .filter(|selector| dns_name(selector))
            .ok_or_else(|| Refusal::perm("missing or invalid selector"))?;
        let identity_domain = match (kind, get(&tags, "i")) {
            (Kind::Dkim, Some(identity)) => identity
                .rsplit_once('@')
                .filter(|(local, host)| {
                    valid_local(local) && dns_name(host) && same_or_subdomain(host, domain)
                })
                .map(|(_, host)| host)
                .ok_or_else(|| Refusal::perm("the identity is not in the signing domain"))?,
            _ => domain,
        };
        let signed: Vec<_> = get(&tags, "h")
            .ok_or_else(|| Refusal::perm("no signed header list"))?
            .split(':')
            .map(trim_fws)
            .collect();
        if !signed
            .iter()
            .all(|name| canon::valid_field_name(name.as_bytes()))
        {
            return Err(Refusal::perm("invalid signed header name"));
        }
        if kind == Kind::Dkim && !signed.iter().any(|name| name.eq_ignore_ascii_case("from")) {
            return Err(Refusal::perm("the From header field is not signed"));
        }
        if get(&tags, "q").is_some_and(|methods| !contains(methods, "dns/txt")) {
            return Err(Refusal::perm("unsupported key query method"));
        }
        let canonicalization = get(&tags, "c").unwrap_or("simple");
        let (header_canon, body_canon) = canonicalization
            .split_once('/')
            .unwrap_or((canonicalization, "simple"));
        let header_canon = Canonicalization::parse(header_canon)
            .ok_or_else(|| Refusal::perm("unsupported canonicalization"))?;
        let body_canon = Canonicalization::parse(body_canon)
            .ok_or_else(|| Refusal::perm("unsupported canonicalization"))?;
        let number = |name| number(&tags, name).ok_or_else(|| Refusal::perm("malformed number"));
        let (timestamp, expiration, length) = (number("t")?, number("x")?, number("l")?);
        if let (Some(start), Some(end)) = (timestamp, expiration)
            && start >= end
        {
            return Err(Refusal::perm("the signature expires before it starts"));
        }
        let b = tags
            .get("b")
            .ok_or_else(|| Refusal::perm("no signature value"))?;
        let signature =
            decode(b.value).ok_or_else(|| Refusal::perm("malformed signature value"))?;
        let valid_length = match algorithm {
            Algorithm::Rsa => (128..=512).contains(&signature.len()),
            Algorithm::Ed25519 => signature.len() == 64,
        };
        if !valid_length {
            return Err(Refusal::perm("the signature has the wrong size"));
        }
        let body_hash = get(&tags, "bh")
            .and_then(decode)
            .and_then(|hash| hash.try_into().ok())
            .ok_or_else(|| Refusal::perm("malformed body hash"))?;
        Ok(Self {
            algorithm,
            domain,
            selector,
            identity_domain,
            signed,
            header_canon,
            body_canon,
            length,
            timestamp,
            expiration,
            body_hash,
            signature,
            b_start: b.start,
            b_end: b.end,
        })
    }

    /// Whether the signature is outside its validity.
    pub(crate) fn out_of_time(&self, times: Times) -> Option<Refusal> {
        if self
            .timestamp
            .is_some_and(|time| time > times.now.saturating_add(300))
        {
            return Some(Refusal::fail("the signature is dated in the future"));
        }
        self.expiration
            .is_some_and(|time| time <= times.received)
            .then(|| Refusal::fail("the signature expired"))
    }

    /// The hash RFC 6376 §3.7 signs: the covered fields and this signature
    /// field (`fields[index]`) without its b= value.
    pub(crate) fn header_hash(&self, fields: &[Header<'_>], index: usize) -> [u8; 32] {
        canon::header_hash(
            fields,
            index,
            &self.signed,
            self.header_canon,
            self.b_start..self.b_end,
        )
    }

    /// The signature header's own claims against the key record and the
    /// header hash.
    pub(crate) fn check_key(&self, record: &str, digest: [u8; 32]) -> Result<(), Refusal> {
        check_key(
            record,
            self.algorithm,
            &self.signature,
            digest,
            !self.identity_domain.eq_ignore_ascii_case(self.domain),
        )
    }
}

/// The key type and the public key of a key record (RFC 6376 §3.6.1) that
/// may check mail signatures. `subdomain_identity` is whether the signature
/// names an identity below its domain, which a `t=s` key forbids.
fn public_key(record: &str, subdomain_identity: bool) -> Result<(&str, Vec<u8>), Refusal> {
    let key = tags(record.as_bytes()).ok_or_else(|| Refusal::perm("malformed key record"))?;
    if key.get("v").is_some_and(|version| {
        version.value != "DKIM1" || key.values().any(|tag| tag.start < version.start)
    }) {
        return Err(Refusal::perm("the record is not a DKIM key"));
    }
    if get(&key, "h").is_some_and(|hashes| !contains(hashes, "sha256")) {
        return Err(Refusal::perm("the key does not allow SHA-256"));
    }
    if get(&key, "s")
        .is_some_and(|services| !contains(services, "*") && !contains(services, "email"))
    {
        return Err(Refusal::perm("the key is not for email"));
    }
    if get(&key, "t").is_some_and(|flags| contains(flags, "s")) && subdomain_identity {
        return Err(Refusal::fail(
            "the key forbids an identity below the signing domain",
        ));
    }
    let public = match get(&key, "p") {
        Some("") => return Err(Refusal::fail("the key was revoked")),
        Some(value) => decode(value).ok_or_else(|| Refusal::perm("malformed public key"))?,
        None => return Err(Refusal::perm("the key record has no public key")),
    };
    Ok((get(&key, "k").unwrap_or("rsa"), public))
}

/// Whether `records`, what DNS holds at the key's name, publish the key of
/// `own`, the record made for it. Receivers accept one record per name only.
pub(crate) fn publication(records: &[String], own: &str) -> DkimPublication {
    match records {
        [] => DkimPublication::Missing,
        [record] => match (public_key(record, false), public_key(own, false)) {
            (Ok(found), Ok(own)) if found == own => DkimPublication::Published,
            _ => DkimPublication::Different,
        },
        _ => DkimPublication::Different,
    }
}

/// Checks a key record and `signature` over `digest` with it; see
/// [`public_key`].
pub(crate) fn check_key(
    record: &str,
    algorithm: Algorithm,
    signature: &[u8],
    digest: [u8; 32],
    subdomain_identity: bool,
) -> Result<(), Refusal> {
    let (kind, public) = public_key(record, subdomain_identity)?;
    let verified = match (algorithm, kind) {
        (Algorithm::Ed25519, "ed25519") => UnparsedPublicKey::new(&ED25519, public)
            .verify(&digest, signature)
            .is_ok(),
        (Algorithm::Rsa, "rsa") => {
            let key = RsaPublicKey::from_public_key_der(&public)
                .or_else(|_| RsaPublicKey::from_pkcs1_der(&public))
                .map_err(|_| Refusal::perm("malformed public key"))?;
            if key.n().bits() < MIN_RSA_BITS {
                return Err(Refusal::neutral("the RSA key is shorter than 1024 bits"));
            }
            key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, signature)
                .is_ok()
        }
        _ => return Err(Refusal::perm("the key type does not match the algorithm")),
    };
    verified
        .then_some(())
        .ok_or_else(|| Refusal::fail("the signature did not verify"))
}

/// One checked `DKIM-Signature` field.
pub(crate) struct Checked {
    pub(crate) result: DkimSignatureResult,
    /// The failed lookup behind a `TempError`.
    pub(crate) error: Option<RemoteError>,
}

/// Canonical body hashes, each computed once.
#[derive(Default)]
struct Bodies {
    simple: OnceCell<Option<[u8; 32]>>,
    relaxed: OnceCell<Option<[u8; 32]>>,
}

impl Bodies {
    fn hash(&self, body: &[u8], signature: &Signature<'_>) -> Option<[u8; 32]> {
        if let Some(length) = signature.length {
            return canon::body_hash(body, signature.body_canon, Some(length));
        }
        let cache = match signature.body_canon {
            Canonicalization::Simple => &self.simple,
            Canonicalization::Relaxed => &self.relaxed,
        };
        *cache.get_or_init(|| canon::body_hash(body, signature.body_canon, None))
    }

    /// Whether the signed octets are the whole canonical body.
    fn covered(&self, body: &[u8], signature: &Signature<'_>) -> bool {
        let whole = match signature.body_canon {
            Canonicalization::Simple => &self.simple,
            Canonicalization::Relaxed => &self.relaxed,
        };
        signature.length.is_none()
            || *whole.get_or_init(|| canon::body_hash(body, signature.body_canon, None))
                == Some(signature.body_hash)
    }
}

/// Checks the `DKIM-Signature` fields of `message` that `wanted` selects,
/// top to bottom. Cheap refusals (syntax, time, body hash) come before any
/// DNS lookup.
pub(crate) fn verify(
    message: &Message<'_>,
    times: Times,
    keys: &mut Keys<'_>,
    wanted: impl Fn(&Signature<'_>) -> bool,
) -> Vec<Checked> {
    let bodies = Bodies::default();
    let mut checked = Vec::new();
    for (index, field) in message.headers.iter().enumerate() {
        if !field.is("DKIM-Signature") {
            continue;
        }
        let mut covered = false;
        let outcome = match Signature::parse(field, Kind::Dkim) {
            Err(refusal) => Err(refusal),
            Ok(signature) if !wanted(&signature) => continue,
            Ok(_) if checked.len() == MAX_SIGNATURES => {
                Err(Refusal::neutral("too many signatures on the message"))
            }
            Ok(signature) => {
                covered = bodies.covered(message.body, &signature);
                check(message, index, &signature, times, keys, &bodies)
            }
        };
        let mut result = describe(field);
        result.unsigned_tail &= !covered;
        let error = match outcome {
            Ok(()) => {
                result.result = AuthVerdict::Pass;
                None
            }
            Err(refusal) => {
                result.result = refusal.verdict;
                result.reason = Some(refusal.reason);
                refusal.error
            }
        };
        checked.push(Checked { result, error });
    }
    checked
}

fn check(
    message: &Message<'_>,
    index: usize,
    signature: &Signature<'_>,
    times: Times,
    keys: &mut Keys<'_>,
    bodies: &Bodies,
) -> Result<(), Refusal> {
    if let Some(refusal) = signature.out_of_time(times) {
        return Err(refusal);
    }
    match bodies.hash(message.body, signature) {
        None => return Err(Refusal::fail("the body is shorter than the signed length")),
        Some(digest) if digest != signature.body_hash => {
            return Err(Refusal::fail("the body hash did not verify"));
        }
        Some(_) => {}
    }
    let record = keys.record(signature.selector, signature.domain)?;
    signature.check_key(&record, signature.header_hash(&message.headers, index))
}

/// What a signature field says about itself, as far as its tags can be read.
fn describe(field: &Header<'_>) -> DkimSignatureResult {
    let tags = tags(field.value).unwrap_or_default();
    let text = |name| get(&tags, name).map(str::to_owned);
    let mut signed_headers: Vec<String> = Vec::new();
    for name in get(&tags, "h").unwrap_or_default().split(':') {
        let name = trim_fws(name).to_ascii_lowercase();
        if !name.is_empty() && !signed_headers.contains(&name) {
            signed_headers.push(name);
        }
    }
    DkimSignatureResult {
        domain: text("d").unwrap_or_default(),
        selector: text("s").unwrap_or_default(),
        identity: text("i"),
        algorithm: text("a").unwrap_or_default(),
        result: AuthVerdict::None,
        reason: None,
        signed_headers,
        body_length_limited: tags.contains_key("l"),
        unsigned_tail: tags.contains_key("l"),
    }
}

/// A key as the engine keeps it: PKCS #8 in a PEM `PRIVATE KEY` block.
fn pem(pkcs8: &[u8]) -> Result<String, MailAuthError> {
    der::pem::encode_string("PRIVATE KEY", der::pem::LineEnding::LF, pkcs8)
        .map_err(|error| MailAuthError::Failed(error.to_string()))
}

/// Makes a signing key: its PEM and the TXT record that publishes it.
pub(crate) fn new_key(algorithm: DkimAlgorithm) -> Result<(String, String), MailAuthError> {
    match algorithm {
        DkimAlgorithm::Ed25519 => {
            let pkcs8 =
                Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| {
                    MailAuthError::Failed("the system cannot generate random keys".into())
                })?;
            let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                .map_err(|error| MailAuthError::Failed(error.to_string()))?;
            Ok((
                pem(pkcs8.as_ref())?,
                record(Algorithm::Ed25519, pair.public_key().as_ref()),
            ))
        }
        DkimAlgorithm::Rsa => {
            let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, RSA_BITS)
                .map_err(|error| MailAuthError::Failed(error.to_string()))?;
            let pkcs8 = key
                .to_pkcs8_der()
                .map_err(|error| MailAuthError::Failed(error.to_string()))?;
            let public = key
                .to_public_key()
                .to_public_key_der()
                .map_err(|error| MailAuthError::Failed(error.to_string()))?;
            Ok((
                pem(pkcs8.as_bytes())?,
                record(Algorithm::Rsa, public.as_bytes()),
            ))
        }
    }
}

/// Reads a private key given as PEM (PKCS #8, or PKCS #1 for RSA).
pub(crate) fn import_key(pem_text: &str) -> Result<(DkimAlgorithm, String, String), MailAuthError> {
    let invalid = |message: &str| MailAuthError::Invalid(message.to_owned());
    let (label, der) = der::pem::decode_vec(pem_text.trim().as_bytes())
        .map_err(|_| invalid("the private key is not valid PEM"))?;
    let pkcs8 = match label {
        "PRIVATE KEY" => der,
        "RSA PRIVATE KEY" => RsaPrivateKey::from_pkcs1_der(&der)
            .map_err(|_| invalid("the RSA private key is malformed"))?
            .to_pkcs8_der()
            .map_err(|_| invalid("the RSA private key is malformed"))?
            .as_bytes()
            .to_vec(),
        _ => return Err(invalid("expected a PRIVATE KEY or RSA PRIVATE KEY block")),
    };
    if let Ok(key) = RsaPrivateKey::from_pkcs8_der(&pkcs8) {
        let bits = key.n().bits();
        if !(RSA_BITS..=MAX_IMPORTED_RSA_BITS).contains(&bits) {
            return Err(invalid("RSA keys must have 2048 to 4096 bits"));
        }
        let public = key
            .to_public_key()
            .to_public_key_der()
            .map_err(|_| invalid("the RSA private key is malformed"))?;
        let record = record(Algorithm::Rsa, public.as_bytes());
        return Ok((DkimAlgorithm::Rsa, pem(&pkcs8)?, record));
    }
    let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .map_err(|_| invalid("the private key is neither RSA nor Ed25519"))?;
    let record = record(Algorithm::Ed25519, pair.public_key().as_ref());
    Ok((DkimAlgorithm::Ed25519, pem(&pkcs8)?, record))
}

/// The TXT record that publishes a public key.
fn record(algorithm: Algorithm, public: &[u8]) -> String {
    let kind = match algorithm {
        Algorithm::Rsa => "rsa",
        Algorithm::Ed25519 => "ed25519",
    };
    format!("v=DKIM1; k={kind}; p={}", STANDARD.encode(public))
}

/// Returns `raw` with a `DKIM-Signature` field on top, relaxed/relaxed,
/// covering [`SIGNED_HEADERS`] and the whole body.
pub(crate) fn sign(
    raw: &[u8],
    signer: &DkimSigner<'_>,
    now: u64,
) -> Result<Vec<u8>, MailAuthError> {
    let invalid = |message: &str| MailAuthError::Invalid(message.to_owned());
    if !dns_name(signer.domain) || !dns_name(signer.selector) {
        return Err(invalid("the signing domain or selector is not a DNS name"));
    }
    let (label, pkcs8) = der::pem::decode_vec(signer.private_key.trim().as_bytes())
        .map_err(|_| invalid("the private key is not valid PEM"))?;
    if label != "PRIVATE KEY" {
        return Err(invalid(
            "the signing key is not a PKCS #8 PRIVATE KEY block",
        ));
    }
    let message =
        Message::parse(raw).ok_or_else(|| invalid("the message is not well-formed RFC 5322"))?;
    let mut names: Vec<&str> = Vec::new();
    for wanted in SIGNED_HEADERS {
        let count = message
            .headers
            .iter()
            .filter(|field| field.is(wanted))
            .count();
        let count = if *wanted == "from" { count + 1 } else { count };
        names.extend(std::iter::repeat_n(*wanted, count));
    }
    if !message.headers.iter().any(|field| field.is("from")) {
        return Err(invalid("the message has no From header field"));
    }
    let body_hash = canon::body_hash(message.body, Canonicalization::Relaxed, None)
        .ok_or_else(|| invalid("the message body is not canonicalizable"))?;
    let algorithm = match signer.algorithm {
        DkimAlgorithm::Rsa => "rsa-sha256",
        DkimAlgorithm::Ed25519 => "ed25519-sha256",
    };
    // Everything but the b= value, folded as the final field will be: the
    // hash covers the field as written (RFC 6376 §3.7).
    let mut field = String::from("DKIM-Signature:");
    let mut line = field.len();
    let mut push = |token: &str, space: bool| {
        if line + token.len() + usize::from(space) > FOLD_AT {
            field.push_str("\r\n\t");
            line = 1;
        } else if space {
            field.push(' ');
            line += 1;
        }
        field.push_str(token);
        line += token.len();
    };
    for token in [
        "v=1;".to_owned(),
        format!("a={algorithm};"),
        "c=relaxed/relaxed;".to_owned(),
        format!("d={};", signer.domain),
        format!("s={};", signer.selector),
        format!("t={now};"),
    ] {
        push(&token, true);
    }
    for (index, name) in names.iter().enumerate() {
        let last = index + 1 == names.len();
        let prefix = if index == 0 { "h=" } else { "" };
        let suffix = if last { ";" } else { ":" };
        push(&format!("{prefix}{name}{suffix}"), index == 0);
    }
    push(&format!("bh={};", STANDARD.encode(body_hash)), true);
    push("b=", true);
    field.push_str("\r\n");
    let mut candidate = field.clone().into_bytes();
    candidate.extend_from_slice(raw);
    let signed_message = Message::parse(&candidate)
        .ok_or_else(|| invalid("the message is not well-formed RFC 5322"))?;
    let value_length = signed_message
        .headers
        .first()
        .map(|header| header.value.len())
        .unwrap_or_default();
    let digest = canon::header_hash(
        &signed_message.headers,
        0,
        &names,
        Canonicalization::Relaxed,
        value_length..value_length,
    );
    let value = match signer.algorithm {
        DkimAlgorithm::Ed25519 => Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
            .map_err(|_| invalid("the key is not an Ed25519 key"))?
            .sign(&digest)
            .as_ref()
            .to_vec(),
        DkimAlgorithm::Rsa => {
            let key = RsaPrivateKey::from_pkcs8_der(&pkcs8)
                .map_err(|_| invalid("the key is not an RSA key"))?;
            key.sign_with_rng(
                &mut rand::rngs::OsRng,
                Pkcs1v15Sign::new::<Sha256>(),
                &digest,
            )
            .map_err(|error| MailAuthError::Failed(error.to_string()))?
        }
    };
    let encoded = STANDARD.encode(value);
    let mut output = field.trim_end_matches("\r\n").to_owned();
    let folded: Vec<&str> = encoded
        .as_bytes()
        .chunks(64)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect();
    output.push_str(&folded.join("\r\n\t"));
    output.push_str("\r\n");
    let mut signed = output.into_bytes();
    signed.extend_from_slice(raw);
    Ok(signed)
}

pub(crate) struct Tag<'a> {
    pub(crate) value: &'a str,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

pub(crate) type Tags<'a> = HashMap<&'a str, Tag<'a>>;

/// Parses the RFC 6376 tag-list without losing raw offsets or accepting duplicates.
pub(crate) fn tags(raw: &[u8]) -> Option<Tags<'_>> {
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

pub(crate) fn trim_fws(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

pub(crate) fn get<'a>(tags: &Tags<'a>, name: &str) -> Option<&'a str> {
    tags.get(name).map(|tag| tag.value)
}

pub(crate) fn contains(list: &str, wanted: &str) -> bool {
    list.split(':').any(|item| trim_fws(item) == wanted)
}

/// `Some(None)` when the tag is absent, `None` when it is not a number.
pub(crate) fn number(tags: &Tags<'_>, name: &str) -> Option<Option<u64>> {
    match get(tags, name) {
        Some(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(Some(value.parse().ok()?))
        }
        Some(_) => None,
        None => Some(None),
    }
}

pub(crate) fn decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<_> = input
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    (!bytes.is_empty()).then_some(())?;
    STANDARD.decode(bytes).ok()
}

pub(crate) fn dns_name(name: &str) -> bool {
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}

pub(crate) fn same_or_subdomain(host: &str, domain: &str) -> bool {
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
