//! DMARC (RFC 9989) evaluated here: the policy record found by the DNS
//! Tree Walk from the `From` domain (its own, its organizational domain's or
//! a public suffix domain's), and whether a passing DKIM signature or SPF
//! result aligns with the `From` domain.
//!
//! SPF counts as the topmost trusted `Authentication-Results` field with an
//! SPF result reports it: a pass further down does not outvote it. When there
//! is none, the check this crate made from the message's `Received` chain
//! counts (see [`crate::spf`]).

use std::collections::HashMap;

use fluxmail_engine::RemoteError;
use fluxmail_proto::{
    AuthVerdict, DkimSignatureResult, DmarcAlignment, DmarcPolicy, DmarcPsd, DmarcResult,
    ReportedAuthentication, SpfCheck, SpfVerdict,
};
use mail_parser::MessageParser;

use crate::canon::Message;
use crate::dkim::{dns_name, trim_fws};
use crate::net::Dns;

/// The one domain a message's `From` header field names (the author
/// domain), lowercase, or why there is none.
pub(crate) fn author_domain(message: &Message<'_>) -> Result<String, &'static str> {
    let mut fields = message.headers.iter().filter(|field| field.is("From"));
    let field = fields
        .next()
        .ok_or("the message has no From header field")?;
    if fields.next().is_some() {
        return Err("the message has several From header fields");
    }
    let mut block = b"From:".to_vec();
    block.extend_from_slice(field.value);
    block.extend_from_slice(b"\r\n\r\n");
    let parsed = MessageParser::new()
        .parse_headers(&block)
        .ok_or("the From header field cannot be read")?;
    let mut addresses = parsed
        .from()
        .into_iter()
        .flat_map(|list| list.mailboxes())
        .filter_map(|mailbox| mailbox.address());
    let address = addresses
        .next()
        .ok_or("the From header field has no address")?;
    if addresses.next().is_some() {
        return Err("the From header field has several addresses");
    }
    let (_, domain) = address
        .trim()
        .rsplit_once('@')
        .ok_or("the From address has no domain")?;
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    if !domain.is_ascii() || !dns_name(&domain) {
        return Err("the From domain is not an ASCII DNS name");
    }
    Ok(domain)
}

/// What a DMARC policy record says (RFC 9989 section 4.7), read.
struct Record {
    policy: DmarcPolicy,
    subdomain_policy: Option<DmarcPolicy>,
    non_existent_policy: Option<DmarcPolicy>,
    testing: bool,
    dkim_alignment: DmarcAlignment,
    spf_alignment: DmarcAlignment,
    percent: Option<u8>,
}

fn policy(value: &str) -> Option<DmarcPolicy> {
    match value.to_ascii_lowercase().as_str() {
        "none" => Some(DmarcPolicy::None),
        "quarantine" => Some(DmarcPolicy::Quarantine),
        "reject" => Some(DmarcPolicy::Reject),
        _ => None,
    }
}

fn alignment(value: Option<&str>) -> DmarcAlignment {
    match value {
        Some(value) if value.eq_ignore_ascii_case("s") => DmarcAlignment::Strict,
        _ => DmarcAlignment::Relaxed,
    }
}

/// The first tag called `wanted` of a record.
fn tag<'a>(text: &'a str, wanted: &str) -> Option<&'a str> {
    text.split(';').find_map(|item| {
        let (name, value) = item.split_once('=')?;
        trim_fws(name)
            .eq_ignore_ascii_case(wanted)
            .then(|| trim_fws(value))
    })
}

/// The `psd` tag: `y`, `n`, or anything else for "unspecified".
fn psd(text: &str) -> DmarcPsd {
    match tag(text, "psd").map(str::to_ascii_lowercase).as_deref() {
        Some("y") => DmarcPsd::Public,
        Some("n") => DmarcPsd::Organizational,
        _ => DmarcPsd::Unspecified,
    }
}

/// Whether `rua` lists at least one syntactically valid URI (`scheme:rest`,
/// with the optional `!size` limit).
fn has_reporting_uri(value: &str) -> bool {
    value.split(',').any(|item| {
        let item = trim_fws(item);
        item.split_once(':').is_some_and(|(scheme, rest)| {
            scheme
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
                && !rest.is_empty()
        })
    })
}

fn parse_record(text: &str) -> Result<Record, &'static str> {
    let (sp, np) = (tag(text, "sp"), tag(text, "np"));
    let extras_valid = sp.is_none_or(|value| policy(value).is_some())
        && np.is_none_or(|value| policy(value).is_some());
    let reports = tag(text, "rua").is_some_and(has_reporting_uri);
    // RFC 9989 section 4.10.1: a record without a usable p= (or with an
    // unusable sp= or np=) still asks for reports when it has a reporting
    // URI, and then counts as p=none.
    let (chosen, subdomain_policy, non_existent_policy) = match tag(text, "p").and_then(policy) {
        Some(found) if extras_valid => (found, sp.and_then(policy), np.and_then(policy)),
        _ if reports => (DmarcPolicy::None, None, None),
        _ => return Err("the DMARC record has no valid policy"),
    };
    Ok(Record {
        policy: chosen,
        subdomain_policy,
        non_existent_policy,
        testing: tag(text, "t").is_some_and(|value| value.eq_ignore_ascii_case("y")),
        dkim_alignment: alignment(tag(text, "adkim")),
        spf_alignment: alignment(tag(text, "aspf")),
        percent: tag(text, "pct")
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse().ok())
            .filter(|percent| *percent <= 100),
    })
}

/// What looking for the record at one domain found.
#[derive(Clone)]
enum Found {
    Record(String),
    None,
    /// Several records: all are discarded (RFC 9989 section 4.10).
    Several,
}

/// A DMARC policy record found while walking the DNS tree.
struct Published {
    domain: String,
    text: String,
    psd: DmarcPsd,
}

/// The DNS lookups of one evaluation. Walks for different domains share
/// their upper names, so every answer is remembered.
struct Lookups<'a> {
    dns: &'a dyn Dns,
    names: HashMap<String, Found>,
    organizations: HashMap<String, String>,
}

impl<'a> Lookups<'a> {
    fn new(dns: &'a dyn Dns) -> Self {
        Self {
            dns,
            names: HashMap::new(),
            organizations: HashMap::new(),
        }
    }

    /// The DMARC policy record published at `_dmarc.<domain>`: the one TXT
    /// record that starts with the version tag.
    fn find(&mut self, domain: &str) -> Result<Found, RemoteError> {
        if let Some(found) = self.names.get(domain) {
            return Ok(found.clone());
        }
        let mut records: Vec<String> = self
            .dns
            .txt(&format!("_dmarc.{domain}."))?
            .into_iter()
            .filter(|record| {
                record
                    .split(';')
                    .next()
                    .and_then(|first| first.split_once('='))
                    .is_some_and(|(name, value)| {
                        trim_fws(name) == "v" && trim_fws(value) == "DMARC1"
                    })
            })
            .collect();
        let found = match records.len() {
            0 => Found::None,
            1 => records.pop().map_or(Found::None, Found::Record),
            _ => Found::Several,
        };
        self.names.insert(domain.to_owned(), found.clone());
        Ok(found)
    }

    /// The DNS Tree Walk (RFC 9989 section 4.10) from `domain`: the policy
    /// records on its way up, longest name first. It starts with `domain`
    /// itself, jumps to the last seven labels of a longer name, then drops one
    /// label at a time, and stops at a record that has `psd=y` or `psd=n`.
    fn walk(&mut self, domain: &str) -> Result<Vec<Published>, RemoteError> {
        let labels: Vec<&str> = domain.split('.').collect();
        let mut found = Vec::new();
        let mut start = 0;
        while let Some(rest) = labels.get(start..).filter(|rest| !rest.is_empty()) {
            let target = rest.join(".");
            if let Found::Record(text) = self.find(&target)? {
                let psd = psd(&text);
                found.push(Published {
                    domain: target,
                    text,
                    psd,
                });
                if psd != DmarcPsd::Unspecified {
                    break;
                }
            }
            start = if start == 0 && labels.len() > WALK_LABELS {
                labels.len() - WALK_LABELS
            } else {
                start + 1
            };
        }
        Ok(found)
    }

    /// The organizational domain of `domain` (RFC 9989 section 4.10.2).
    fn organizational(&mut self, domain: &str) -> Result<String, RemoteError> {
        if let Some(known) = self.organizations.get(domain) {
            return Ok(known.clone());
        }
        let records = self.walk(domain)?;
        let organizational = organizational(domain, &records);
        self.organizations
            .insert(domain.to_owned(), organizational.clone());
        Ok(organizational)
    }
}

/// The labels at which a tree walk jumps down to (RFC 9989 section 4.10
/// step 4): a name with more than eight labels continues with its last
/// seven.
const WALK_LABELS: usize = 7;

/// The organizational domain of `start` given the records its tree walk
/// found, longest name first (RFC 9989 section 4.10.2): the record with
/// `psd=n`; else the name one label below a `psd=y` record other than the
/// one at `start`; else the shortest name with a record. Without a record
/// it is `start` itself.
fn organizational(start: &str, records: &[Published]) -> String {
    for record in records {
        match record.psd {
            DmarcPsd::Organizational => return record.domain.clone(),
            DmarcPsd::Public if record.domain != start => {
                return below(start, &record.domain);
            }
            DmarcPsd::Public | DmarcPsd::Unspecified => {}
        }
    }
    records
        .last()
        .map_or_else(|| start.to_owned(), |record| record.domain.clone())
}

/// The name one label below `ancestor` on the way to `start`.
fn below(start: &str, ancestor: &str) -> String {
    let wanted = ancestor.split('.').count() + 1;
    let labels: Vec<&str> = start.split('.').collect();
    labels
        .get(labels.len().saturating_sub(wanted)..)
        .map_or_else(|| start.to_owned(), |rest| rest.join("."))
}

/// The record that governs `from` (RFC 9989 section 4.10.1): its own, else
/// the organizational domain's, else its public suffix domain's.
fn applicable<'a>(
    from: &str,
    records: &'a [Published],
    organization: &str,
) -> Option<&'a Published> {
    records
        .first()
        .filter(|record| record.domain == from)
        .or_else(|| records.iter().find(|record| record.domain == organization))
        .or_else(|| {
            records
                .last()
                .filter(|record| record.psd == DmarcPsd::Public)
        })
}

/// One level milder: what a failing message gets while the owner tests
/// (`t=y`).
fn milder(policy: DmarcPolicy) -> DmarcPolicy {
    match policy {
        DmarcPolicy::Reject => DmarcPolicy::Quarantine,
        DmarcPolicy::Quarantine | DmarcPolicy::None => DmarcPolicy::None,
    }
}

/// Whether `name` is `ancestor` or below it.
fn within(name: &str, ancestor: &str) -> bool {
    name.strip_suffix(ancestor)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Whether `identifier`, authenticated by DKIM or SPF, aligns with `from`,
/// whose organizational domain is `organization`.
///
/// An organizational domain is the name itself or one above it, so a name
/// outside `organization` cannot share it. Its DNS is not asked: whoever
/// forges `from` controls it, and could turn the failure into a check that
/// got no answer.
fn aligned(
    lookups: &mut Lookups<'_>,
    identifier: &str,
    from: &str,
    organization: &str,
    mode: DmarcAlignment,
) -> Result<bool, RemoteError> {
    let identifier = identifier.trim_end_matches('.').to_ascii_lowercase();
    if identifier == from {
        return Ok(true);
    }
    if mode == DmarcAlignment::Strict
        || !dns_name(&identifier)
        || !within(&identifier, organization)
    {
        return Ok(false);
    }
    Ok(lookups.organizational(&identifier)? == organization)
}

/// Evaluates DMARC (RFC 9989) for the message. `shown` are the `From`
/// addresses as the reader is shown them, `dkim` the DKIM results made for
/// it, `reported` the trusted `Authentication-Results` fields and `spf` the
/// SPF check made here, which counts only when it passed.
pub(crate) fn evaluate(
    message: &Message<'_>,
    shown: &[String],
    dkim: &[DkimSignatureResult],
    reported: &[ReportedAuthentication],
    spf: Option<&SpfCheck>,
    dns: &dyn Dns,
) -> DmarcResult {
    let mut result = DmarcResult {
        result: AuthVerdict::None,
        reason: None,
        from_domain: None,
        record_domain: None,
        policy: None,
        subdomain_policy: None,
        non_existent_subdomain_policy: None,
        psd: DmarcPsd::Unspecified,
        testing: false,
        organizational_domain: None,
        effective_policy: None,
        percent: None,
        dkim_alignment: DmarcAlignment::Relaxed,
        spf_alignment: DmarcAlignment::Relaxed,
        dkim_aligned: false,
        spf_aligned: false,
        unsigned_tail: false,
        several_from: message
            .headers
            .iter()
            .filter(|field| field.is("From"))
            .nth(1)
            .is_some(),
    };
    let from = match author_domain(message) {
        Ok(domain) => domain,
        Err(reason) => {
            result.reason = Some(reason.to_owned());
            return result;
        }
    };
    // Bytes in another charset can be read as another address than the one
    // the strict parse above names: a pass would vouch for a name the reader
    // does not see.
    if !matches!(shown, [address] if fluxmail_proto::author_domain(address)
        .is_some_and(|domain| domain.trim_end_matches('.') == from))
    {
        result.reason = Some("the From address shown is of another domain".to_owned());
        return result;
    }
    result.from_domain = Some(from.clone());
    let mut lookups = Lookups::new(dns);
    let records = match lookups.walk(&from) {
        Ok(records) => records,
        Err(error) => {
            result.result = AuthVerdict::TempError;
            result.reason = Some(error.to_string());
            return result;
        }
    };
    let organization = organizational(&from, &records);
    let Some(published) = applicable(&from, &records, &organization) else {
        result.reason = Some(
            if matches!(lookups.names.get(&from), Some(Found::Several)) {
                "the domain publishes several DMARC records"
            } else {
                "the domain publishes no DMARC record"
            }
            .to_owned(),
        );
        return result;
    };
    result.record_domain = Some(published.domain.clone());
    result.organizational_domain = Some(organization.clone());
    result.psd = published.psd;
    let record = match parse_record(&published.text) {
        Ok(record) => record,
        Err(reason) => {
            result.result = AuthVerdict::PermError;
            result.reason = Some(reason.to_owned());
            return result;
        }
    };
    result.policy = Some(record.policy);
    result.subdomain_policy = record.subdomain_policy;
    result.non_existent_subdomain_policy = record.non_existent_policy;
    result.testing = record.testing;
    result.percent = record.percent;
    result.dkim_alignment = record.dkim_alignment;
    result.spf_alignment = record.spf_alignment;
    // The record of a parent domain speaks of its subdomains with `sp`, and
    // with `np` for one that does not exist.
    let mut effective = record.policy;
    if published.domain != from {
        let missing = match record.non_existent_policy {
            Some(_) => match dns.exists(&format!("{from}.")) {
                Ok(exists) => !exists,
                Err(error) => {
                    result.result = AuthVerdict::TempError;
                    result.reason = Some(error.to_string());
                    return result;
                }
            },
            None => false,
        };
        effective = match (missing, record.non_existent_policy) {
            (true, Some(np)) => np,
            (true, None) | (false, _) => record.subdomain_policy.unwrap_or(record.policy),
        };
    }
    result.effective_policy = Some(if record.testing {
        milder(effective)
    } else {
        effective
    });
    let mut error = None;
    let mut remember = |outcome: Result<bool, RemoteError>| match outcome {
        Ok(aligned) => aligned,
        Err(failure) => {
            error.get_or_insert(failure);
            false
        }
    };
    // A check of an aligned domain that got no answer: it might have passed.
    let mut unanswered = None;
    for signature in dkim {
        if !matches!(signature.result, AuthVerdict::Pass | AuthVerdict::TempError)
            || signature.domain.is_empty()
        {
            continue;
        }
        let outcome = aligned(
            &mut lookups,
            &signature.domain,
            &from,
            &organization,
            record.dkim_alignment,
        );
        if !remember(outcome) {
            continue;
        }
        if signature.result == AuthVerdict::TempError {
            unanswered.get_or_insert_with(|| {
                signature
                    .reason
                    .clone()
                    .unwrap_or_else(|| "the DKIM key could not be looked up".to_owned())
            });
            continue;
        }
        result.dkim_aligned = true;
        result.unsigned_tail = signature.unsigned_tail;
        if !result.unsigned_tail {
            break;
        }
    }
    let checked = match reported.iter().find_map(|server| server.spf.as_ref()) {
        Some(spf) => spf.domain.as_deref().map(|domain| (spf.result, domain)),
        None => spf.map(|check| (check.result, check.domain.as_str())),
    };
    if let Some((verdict @ (SpfVerdict::Pass | SpfVerdict::TempError), domain)) = checked {
        let outcome = aligned(
            &mut lookups,
            domain,
            &from,
            &organization,
            record.spf_alignment,
        );
        if remember(outcome) {
            if verdict == SpfVerdict::Pass {
                result.spf_aligned = true;
                result.unsigned_tail = false;
            } else {
                unanswered.get_or_insert_with(|| "the SPF check got no answer".to_owned());
            }
        }
    }
    if result.dkim_aligned || result.spf_aligned {
        result.result = AuthVerdict::Pass;
    } else if let Some(reason) = error.map(|failure| failure.to_string()).or(unanswered) {
        result.result = AuthVerdict::TempError;
        result.reason = Some(reason);
    } else {
        result.result = AuthVerdict::Fail;
        result.reason = Some("no authenticated domain aligns with the From domain".to_owned());
    }
    result
}
