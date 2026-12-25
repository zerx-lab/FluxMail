//! ARC (RFC 8617) chain validation: the cv= values of the seals, the
//! signature of the newest `ARC-Message-Signature` and the `ARC-Seal`
//! signature of every set.

use std::collections::BTreeMap;

use fluxmail_proto::{ArcResult, AuthVerdict};
use sha2::{Digest, Sha256};

use crate::canon::{self, Canonicalization, Header, Message};
use crate::dkim::{
    Algorithm, Keys, Kind, Refusal, Signature, check_key, decode, dns_name, get, number, tags,
};
use crate::received::Times;

/// RFC 8617 §4.2.1: instances run from 1 to 50.
const MAX_INSTANCES: u32 = 50;

const SEAL: &str = "ARC-Seal";
const MESSAGE_SIGNATURE: &str = "ARC-Message-Signature";
const RESULTS: &str = "ARC-Authentication-Results";

/// The header fields (by index) of one ARC set.
#[derive(Default, Clone, Copy)]
struct Set {
    results: Option<usize>,
    message_signature: Option<usize>,
    seal: Option<usize>,
}

pub(crate) fn validate(message: &Message<'_>, times: Times, keys: &mut Keys<'_>) -> ArcResult {
    let mut sets: BTreeMap<u32, Set> = BTreeMap::new();
    let mut duplicate = false;
    for (index, field) in message.headers.iter().enumerate() {
        let (slot, instance): (fn(&mut Set) -> &mut Option<usize>, _) = if field.is(SEAL) {
            (|set| &mut set.seal, instance(field.value, false))
        } else if field.is(MESSAGE_SIGNATURE) {
            (
                |set| &mut set.message_signature,
                instance(field.value, false),
            )
        } else if field.is(RESULTS) {
            (|set| &mut set.results, instance(field.value, true))
        } else {
            continue;
        };
        let Some(instance) = instance else {
            // An ARC field without a usable instance number breaks the chain.
            return failed(
                sets.len(),
                None,
                "an ARC field has no valid instance number",
                Vec::new(),
            );
        };
        let entry = slot(sets.entry(instance).or_default());
        duplicate |= entry.replace(index).is_some();
    }
    let count = sets.len();
    if count == 0 {
        return ArcResult {
            result: AuthVerdict::None,
            instances: 0,
            failed_instance: None,
            reason: None,
            sealers: Vec::new(),
        };
    }
    let complete = !duplicate
        && sets.iter().zip(1..).all(|((instance, set), expected)| {
            *instance == expected
                && set.results.is_some()
                && set.message_signature.is_some()
                && set.seal.is_some()
        });
    if !complete {
        return failed(
            count,
            None,
            "the ARC sets are incomplete, duplicated or numbered out of order",
            Vec::new(),
        );
    }
    let ordered: Vec<(u32, Set)> = sets.into_iter().collect();
    let seals: Vec<Option<Seal<'_>>> = ordered
        .iter()
        .map(|(_, set)| {
            set.seal
                .and_then(|index| message.headers.get(index))
                .and_then(Seal::parse)
        })
        .collect();
    let sealers: Vec<String> = seals
        .iter()
        .map(|seal| {
            seal.as_ref()
                .map(|seal| seal.domain.to_owned())
                .unwrap_or_default()
        })
        .collect();
    let fail = |instance: u32, reason: &str| failed(count, Some(instance), reason, sealers.clone());
    for ((instance, _), seal) in ordered.iter().zip(&seals) {
        let Some(seal) = seal else {
            return fail(*instance, "the ARC-Seal is malformed");
        };
        match (*instance, seal.cv) {
            (_, "fail") => return fail(*instance, "a sealer recorded a failed chain"),
            (1, "none") => {}
            (1, _) => return fail(*instance, "the first ARC-Seal must say cv=none"),
            (_, "pass") => {}
            _ => return fail(*instance, "a later ARC-Seal must say cv=pass"),
        }
    }
    // The lowest failing instance is the one that broke the chain: every
    // seal after it covers it too.
    for (position, ((instance, _), seal)) in ordered.iter().zip(&seals).enumerate() {
        let Some(seal) = seal else { continue };
        if let Err(refusal) = check_seal(message, &ordered, position, seal, keys) {
            return refused(count, *instance, refusal, sealers);
        }
    }
    let newest = ordered.last().and_then(|(instance, set)| {
        let field = set
            .message_signature
            .and_then(|index| message.headers.get(index))?;
        Some((*instance, set.message_signature?, field))
    });
    let Some((instance, index, field)) = newest else {
        return fail(
            count_u32(count),
            "the newest ARC set has no message signature",
        );
    };
    if let Err(refusal) = check_message_signature(message, index, field, times, keys) {
        return refused(count, instance, refusal, sealers);
    }
    ArcResult {
        result: AuthVerdict::Pass,
        instances: count_u32(count),
        failed_instance: None,
        reason: None,
        sealers,
    }
}

fn count_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn failed(count: usize, instance: Option<u32>, reason: &str, sealers: Vec<String>) -> ArcResult {
    ArcResult {
        result: AuthVerdict::Fail,
        instances: count_u32(count),
        failed_instance: instance,
        reason: Some(reason.to_owned()),
        sealers,
    }
}

fn refused(count: usize, instance: u32, refusal: Refusal, sealers: Vec<String>) -> ArcResult {
    let mut result = failed(count, Some(instance), &refusal.reason, sealers);
    if refusal.verdict == AuthVerdict::TempError {
        result.result = AuthVerdict::TempError;
    }
    result
}

/// The instance number: the `i=` tag of a seal or a message signature, or
/// the leading `i=` of an `ARC-Authentication-Results` field.
fn instance(value: &[u8], leading: bool) -> Option<u32> {
    let number = if leading {
        let text = std::str::from_utf8(value).ok()?;
        let first = text.split(';').next()?;
        let (name, digits) = first.split_once('=')?;
        (crate::dkim::trim_fws(name) == "i").then_some(crate::dkim::trim_fws(digits).to_owned())?
    } else {
        get(&tags(value)?, "i")?.to_owned()
    };
    number
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| number.parse::<u32>().ok())
        .flatten()
        .filter(|instance| (1..=MAX_INSTANCES).contains(instance))
}

struct Seal<'a> {
    algorithm: Algorithm,
    domain: &'a str,
    selector: &'a str,
    cv: &'a str,
    signature: Vec<u8>,
    b_start: usize,
    b_end: usize,
}

impl<'a> Seal<'a> {
    fn parse(field: &Header<'a>) -> Option<Self> {
        let tags = tags(field.value)?;
        let algorithm = match get(&tags, "a")? {
            "rsa-sha256" => Algorithm::Rsa,
            "ed25519-sha256" => Algorithm::Ed25519,
            _ => return None,
        };
        let b = tags.get("b")?;
        number(&tags, "t")?;
        Some(Self {
            algorithm,
            domain: get(&tags, "d").filter(|domain| dns_name(domain))?,
            selector: get(&tags, "s").filter(|selector| dns_name(selector))?,
            cv: get(&tags, "cv")?,
            signature: decode(b.value)?,
            b_start: b.start,
            b_end: b.end,
        })
    }
}

/// Checks the seal at `position`: its signature covers the fields of sets 1
/// through its own (RFC 8617 §5.1.1), each canonicalized relaxed, the seal's
/// own b= value empty and no line break after it.
fn check_seal(
    message: &Message<'_>,
    ordered: &[(u32, Set)],
    position: usize,
    seal: &Seal<'_>,
    keys: &mut Keys<'_>,
) -> Result<(), Refusal> {
    let record = keys.record(seal.selector, seal.domain)?;
    let mut hash = Sha256::new();
    let covered = ordered.get(..=position).unwrap_or_default();
    for (offset, (_, set)) in covered.iter().enumerate() {
        let last = offset == position;
        for (kind, index) in [(0, set.results), (1, set.message_signature), (2, set.seal)] {
            let field = index
                .and_then(|index| message.headers.get(index))
                .ok_or_else(|| Refusal::fail("an ARC set is incomplete"))?;
            if last && kind == 2 {
                let before = field.value.get(..seal.b_start).unwrap_or_default();
                let after = field.value.get(seal.b_end..).unwrap_or_default();
                canon::header(
                    &mut hash,
                    field.name,
                    before,
                    after,
                    Canonicalization::Relaxed,
                );
            } else {
                canon::header(
                    &mut hash,
                    field.name,
                    field.value,
                    &[],
                    Canonicalization::Relaxed,
                );
                hash.update(b"\r\n");
            }
        }
    }
    check_key(
        &record,
        seal.algorithm,
        &seal.signature,
        hash.finalize().into(),
        false,
    )
}

fn check_message_signature(
    message: &Message<'_>,
    index: usize,
    field: &Header<'_>,
    times: Times,
    keys: &mut Keys<'_>,
) -> Result<(), Refusal> {
    let signature = Signature::parse(field, Kind::ArcMessage)?;
    if let Some(refusal) = signature.out_of_time(times) {
        return Err(refusal);
    }
    match canon::body_hash(message.body, signature.body_canon, signature.length) {
        Some(digest) if digest == signature.body_hash => {}
        _ => {
            return Err(Refusal::fail(
                "the body hash of the ARC-Message-Signature did not verify",
            ));
        }
    }
    let record = keys.record(signature.selector, signature.domain)?;
    signature.check_key(&record, signature.header_hash(&message.headers, index))
}
