//! DMARC (RFC 7489) evaluated here: the policy record at the `From` domain
//! or its organizational domain, and whether a passing DKIM signature or
//! the receiving server's SPF pass aligns with the `From` domain.
//!
//! SPF is not evaluated by this client. It would need the IP address that
//! delivered the message to the receiving server, which only that server
//! knows with certainty; so SPF counts only as the trusted
//! `Authentication-Results` field of the account's own server reports it.

use fluxmail_proto::{
    AuthVerdict, DkimSignatureResult, DmarcAlignment, DmarcPolicy, DmarcResult,
    ReportedAuthentication, SpfVerdict,
};
use mail_parser::MessageParser;

use crate::canon::Message;
use crate::dkim::{dns_name, trim_fws};
use crate::net::Dns;
use crate::results::organizational_domain;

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

struct Record {
    policy: DmarcPolicy,
    subdomain_policy: Option<DmarcPolicy>,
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

fn parse_record(text: &str) -> Result<Record, &'static str> {
    let tag = |wanted: &str| {
        text.split(';').find_map(|item| {
            let (name, value) = item.split_once('=')?;
            trim_fws(name)
                .eq_ignore_ascii_case(wanted)
                .then(|| trim_fws(value))
        })
    };
    let policy_tag = tag("p").and_then(policy);
    // RFC 7489 §6.3: a record without a usable p= still asks for reports
    // when it has rua=, and then counts as p=none.
    let chosen = match (policy_tag, tag("rua")) {
        (Some(found), _) => found,
        (None, Some(rua)) if !rua.is_empty() => DmarcPolicy::None,
        (None, _) => return Err("the DMARC record has no valid policy"),
    };
    Ok(Record {
        policy: chosen,
        subdomain_policy: tag("sp").and_then(policy),
        dkim_alignment: alignment(tag("adkim")),
        spf_alignment: alignment(tag("aspf")),
        percent: tag("pct")
            .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse().ok())
            .filter(|percent| *percent <= 100),
    })
}

/// What looking for the record at one domain found.
enum Found {
    Record(String),
    None,
    Several,
}

fn find(dns: &dyn Dns, domain: &str) -> Result<Found, fluxmail_engine::RemoteError> {
    let mut records: Vec<String> = dns
        .txt(&format!("_dmarc.{domain}."))?
        .into_iter()
        .filter(|record| {
            record
                .split(';')
                .next()
                .and_then(|first| first.split_once('='))
                .is_some_and(|(name, value)| trim_fws(name) == "v" && trim_fws(value) == "DMARC1")
        })
        .collect();
    Ok(match records.len() {
        0 => Found::None,
        1 => records.pop().map_or(Found::None, Found::Record),
        _ => Found::Several,
    })
}

fn aligned(authenticated: &str, author: &str, mode: DmarcAlignment) -> bool {
    match mode {
        DmarcAlignment::Strict => authenticated.eq_ignore_ascii_case(author),
        DmarcAlignment::Relaxed => {
            organizational_domain(authenticated) == organizational_domain(author)
        }
    }
}

/// Evaluates DMARC for the message. `dkim` are the DKIM results made for
/// it and `reported` the trusted `Authentication-Results` fields.
pub(crate) fn evaluate(
    message: &Message<'_>,
    dkim: &[DkimSignatureResult],
    reported: &[ReportedAuthentication],
    dns: &dyn Dns,
) -> DmarcResult {
    let mut result = DmarcResult {
        result: AuthVerdict::None,
        reason: None,
        from_domain: None,
        record_domain: None,
        policy: None,
        subdomain_policy: None,
        percent: None,
        dkim_alignment: DmarcAlignment::Relaxed,
        spf_alignment: DmarcAlignment::Relaxed,
        dkim_aligned: false,
        spf_aligned: false,
    };
    let from = match author_domain(message) {
        Ok(domain) => domain,
        Err(reason) => {
            result.reason = Some(reason.to_owned());
            return result;
        }
    };
    result.from_domain = Some(from.clone());
    let organizational = organizational_domain(&from);
    let mut domains = vec![from.as_str()];
    if organizational != from {
        domains.push(&organizational);
    }
    let mut found = None;
    for domain in domains {
        match find(dns, domain) {
            Ok(Found::Record(text)) => {
                found = Some((domain.to_owned(), text));
                break;
            }
            Ok(Found::None) => {}
            Ok(Found::Several) => {
                result.reason = Some("the domain publishes several DMARC records".to_owned());
                return result;
            }
            Err(error) => {
                result.result = AuthVerdict::TempError;
                result.reason = Some(error.to_string());
                return result;
            }
        }
    }
    let Some((record_domain, text)) = found else {
        result.reason = Some("the domain publishes no DMARC record".to_owned());
        return result;
    };
    result.record_domain = Some(record_domain.clone());
    let record = match parse_record(&text) {
        Ok(record) => record,
        Err(reason) => {
            result.result = AuthVerdict::PermError;
            result.reason = Some(reason.to_owned());
            return result;
        }
    };
    result.policy = Some(record.policy);
    result.subdomain_policy = record.subdomain_policy;
    result.percent = record.percent;
    result.dkim_alignment = record.dkim_alignment;
    result.spf_alignment = record.spf_alignment;
    result.dkim_aligned = dkim.iter().any(|signature| {
        signature.result == AuthVerdict::Pass
            && !signature.domain.is_empty()
            && aligned(&signature.domain, &from, record.dkim_alignment)
    });
    result.spf_aligned = reported
        .iter()
        .filter_map(|server| server.spf.as_ref())
        .any(|spf| {
            spf.result == SpfVerdict::Pass
                && spf
                    .domain
                    .as_deref()
                    .is_some_and(|domain| aligned(domain, &from, record.spf_alignment))
        });
    if result.dkim_aligned || result.spf_aligned {
        result.result = AuthVerdict::Pass;
    } else {
        result.result = AuthVerdict::Fail;
        result.reason = Some("no authenticated domain aligns with the From domain".to_owned());
    }
    result
}
