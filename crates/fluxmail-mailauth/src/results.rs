//! `Authentication-Results` (RFC 8601) as the account's own receiving
//! server writes it, and the rule that decides which fields to believe.
//!
//! Any sender can put an `Authentication-Results` field in a message it
//! writes, so a field counts only when both hold:
//!
//! 1. Its `authserv-id` belongs to the account's receiving infrastructure:
//!    the host has the same organizational domain as one of the hosts the
//!    engine names (the account's mail server, the provider's domains, the
//!    domain of the address).
//! 2. It sits in the receiving block at the top of the message (see
//!    [`crate::received`]), above the `Received` field of the border server.
//!    The one exception is Gmail, whose border server writes its report
//!    right below that field: there the first field counts, if it carries
//!    that server's name.
//!
//! The name alone never makes a field count: RFC 8601 §5 asks a server to
//! remove forged fields that claim its name, but not every server does, and
//! none has to remove one that names a neighbour. Of several fields with one
//! `authserv-id` the topmost counts.

use std::net::IpAddr;

use fluxmail_proto::{AuthVerdict, ReportedAuthentication, ReportedDkim, SpfReport, SpfVerdict};

use crate::received::{Block, GOOGLE_MX};

/// The organizational domain of `host` (RFC 7489 §3.2), lowercase; the
/// host itself when it has none, as for `localhost`.
pub(crate) fn organizational_domain(host: &str) -> String {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&host).map_or(host.clone(), str::to_owned)
}

/// The hosts of the account's receiving infrastructure, by organizational
/// domain: a host belongs to it when it shares one with a host the engine
/// names.
pub(crate) struct Infrastructure(Vec<String>);

impl Infrastructure {
    pub(crate) fn new(receiving: &[String]) -> Self {
        Self(
            receiving
                .iter()
                .map(|host| organizational_domain(host))
                .collect(),
        )
    }

    pub(crate) fn owns(&self, host: &str) -> bool {
        self.0.contains(&organizational_domain(host))
    }
}

/// The `Authentication-Results` fields that the receiving infrastructure
/// wrote, top to bottom.
pub(crate) fn trusted(block: &Block<'_>, receiving: &[String]) -> Vec<ReportedAuthentication> {
    let infrastructure = Infrastructure::new(receiving);
    let read = |value: &[u8]| std::str::from_utf8(value).ok().and_then(parse);
    let google = block
        .google_report
        .and_then(read)
        .filter(|parsed| parsed.authserv_id == GOOGLE_MX);
    let mut reported: Vec<ReportedAuthentication> = Vec::new();
    for parsed in block
        .reports
        .iter()
        .filter_map(|value| read(value))
        .chain(google)
    {
        if infrastructure.owns(&parsed.authserv_id)
            && !reported
                .iter()
                .any(|seen| seen.authserv_id == parsed.authserv_id)
        {
            reported.push(parsed);
        }
    }
    reported
}

pub(crate) enum By {
    Host(String),
    /// An address (an internal hop).
    Internal,
    Missing,
}

/// The host in the `by` clause of a `Received` field.
pub(crate) fn received_by(value: &[u8]) -> By {
    let Some(text) = std::str::from_utf8(value).ok().map(strip_comments) else {
        return By::Missing;
    };
    let mut tokens = text.split_whitespace();
    while let Some(token) = tokens.next() {
        if token.eq_ignore_ascii_case("by") {
            return match tokens.next() {
                None => By::Missing,
                Some(host) => {
                    let host = host.trim_matches(['[', ']', ';']);
                    if host.parse::<IpAddr>().is_ok() {
                        By::Internal
                    } else {
                        By::Host(host.to_owned())
                    }
                }
            };
        }
    }
    By::Missing
}

/// Removes RFC 5322 comments, which nest; quoted strings may contain
/// parentheses.
pub(crate) fn strip_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let (mut depth, mut quoted, mut escaped) = (0_u32, false, false);
    for ch in text.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                output.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                if depth == 0 {
                    output.push(ch);
                }
            }
            '"' if depth == 0 => {
                quoted = !quoted;
                output.push(ch);
            }
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            _ if depth == 0 => output.push(ch),
            _ => {}
        }
    }
    output
}

/// Splits at `separator`, except inside quoted strings.
fn split_outside_quotes(text: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (at, ch) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && quoted {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if !quoted && separator(ch) {
            if let Some(part) = text.get(start..at) {
                parts.push(part);
            }
            start = at + ch.len_utf8();
        }
    }
    if let Some(part) = text.get(start..) {
        parts.push(part);
    }
    parts
}

fn unquote(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let mut output = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped || ch != '\\' {
            output.push(ch);
            escaped = false;
        } else {
            escaped = true;
        }
    }
    output
}

fn parse(value: &str) -> Option<ReportedAuthentication> {
    let text = strip_comments(value);
    let mut segments = split_outside_quotes(&text, |ch| ch == ';').into_iter();
    let mut head = segments.next()?.split_whitespace();
    let authserv_id = head.next().filter(|id| !id.contains('='))?;
    // The version, when there is one, is a number.
    if head
        .next()
        .is_some_and(|version| !version.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let mut reported = ReportedAuthentication {
        authserv_id: authserv_id.trim_end_matches('.').to_ascii_lowercase(),
        spf: None,
        dkim: Vec::new(),
        dmarc: None,
        dmarc_domain: None,
    };
    for segment in segments {
        let mut tokens = split_outside_quotes(segment, char::is_whitespace)
            .into_iter()
            .filter(|token| !token.is_empty());
        let Some((method, result)) = tokens.next().and_then(|token| token.split_once('=')) else {
            continue;
        };
        let method = method
            .split('/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let properties: Vec<(String, String)> = tokens
            .filter_map(|token| token.split_once('='))
            .map(|(name, value)| (name.to_ascii_lowercase(), unquote(value)))
            .collect();
        let property = |name: &str| {
            properties
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let result = result.to_ascii_lowercase();
        match method.as_str() {
            "spf" if reported.spf.is_none() => {
                if let Some(result) = spf_verdict(&result) {
                    let domain = property("smtp.mailfrom")
                        .map(|sender| sender.rsplit_once('@').map_or(sender, |(_, host)| host))
                        .or_else(|| property("smtp.helo"))
                        .filter(|domain| !domain.is_empty())
                        .map(|domain| domain.to_ascii_lowercase());
                    reported.spf = Some(SpfReport { result, domain });
                }
            }
            "dkim" => {
                if let Some(result) = verdict(&result) {
                    let domain = property("header.d")
                        .or_else(|| {
                            property("header.i").map(|identity| {
                                identity.rsplit_once('@').map_or(identity, |(_, host)| host)
                            })
                        })
                        .filter(|domain| !domain.is_empty())
                        .map(|domain| domain.to_ascii_lowercase());
                    reported.dkim.push(ReportedDkim {
                        result,
                        domain,
                        selector: property("header.s").map(str::to_owned),
                    });
                }
            }
            "dmarc" if reported.dmarc.is_none() => {
                reported.dmarc = verdict(&result);
                reported.dmarc_domain = property("header.from")
                    .map(|author| author.rsplit_once('@').map_or(author, |(_, host)| host))
                    .map(|domain| domain.trim_end_matches('.').to_ascii_lowercase())
                    .filter(|domain| !domain.is_empty());
            }
            _ => {}
        }
    }
    Some(reported)
}

fn verdict(result: &str) -> Option<AuthVerdict> {
    Some(match result {
        "none" => AuthVerdict::None,
        "pass" => AuthVerdict::Pass,
        "fail" => AuthVerdict::Fail,
        "neutral" | "policy" => AuthVerdict::Neutral,
        "temperror" => AuthVerdict::TempError,
        "permerror" => AuthVerdict::PermError,
        _ => return None,
    })
}

fn spf_verdict(result: &str) -> Option<SpfVerdict> {
    Some(match result {
        "none" => SpfVerdict::None,
        "pass" => SpfVerdict::Pass,
        "fail" | "hardfail" => SpfVerdict::Fail,
        "softfail" => SpfVerdict::SoftFail,
        "neutral" => SpfVerdict::Neutral,
        "temperror" => SpfVerdict::TempError,
        "permerror" => SpfVerdict::PermError,
        _ => return None,
    })
}
