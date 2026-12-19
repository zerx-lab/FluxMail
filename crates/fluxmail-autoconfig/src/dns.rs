//! DNS questions over HTTPS, in the JSON form Cloudflare and Google serve
//! (`application/dns-json`).
//!
//! No resolver crate: an async one would drag in a runtime, and the system
//! resolver offers no SRV or MX lookup from portable code (nor on iOS and
//! Android). The price is privacy: the resolver learns which domains the
//! person set up mail for (the part after the `@`, never the local part),
//! and it is a third party that is trusted for the answers. The resolvers
//! are configurable, and DNS can be turned off altogether.
//!
//! Resolvers come as an ordered list. A question goes to the first one; when
//! its exchange fails (no connection, TLS error, timeout) the next one is
//! asked, and the rest of the lookup stays with the one that answered, so a
//! blocked resolver costs one timeout, not one per question. A resolver that
//! answers, even with "no such name", is believed.

use std::cell::Cell;

use serde::Deserialize;

use crate::fetch::{Fetch, Request, Unreachable};
use crate::template::percent_encode;
use crate::valid;

const ACCEPT: &str = "application/dns-json";

/// More records than any real service publishes.
const MAX_RECORDS: usize = 32;

const SRV: Kind = Kind {
    name: "SRV",
    code: 33,
};
const MX: Kind = Kind {
    name: "MX",
    code: 15,
};
const TXT: Kind = Kind {
    name: "TXT",
    code: 16,
};

struct Kind {
    name: &'static str,
    code: u16,
}

/// The URL given as a resolver is not usable.
#[derive(Debug, thiserror::Error)]
#[error("a DNS-over-HTTPS resolver URL must be https://host[:port]/path without a query: {0:?}")]
pub struct InvalidResolver(String);

/// Checks that every URL of `urls` can serve as the base of a
/// DNS-over-HTTPS JSON query, and that there is one at least.
pub(crate) fn check_all(urls: &[&str]) -> Result<(), InvalidResolver> {
    if urls.is_empty() {
        return Err(InvalidResolver(String::new()));
    }
    urls.iter().try_for_each(|url| check(url))
}

fn check(url: &str) -> Result<(), InvalidResolver> {
    if valid::https_host(url).is_some() && !url.contains(['?', '#']) {
        Ok(())
    } else {
        Err(InvalidResolver(url.to_owned()))
    }
}

/// A service record (RFC 2782). The target is a valid host name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Srv {
    pub(crate) priority: u16,
    pub(crate) weight: u16,
    pub(crate) port: u16,
    pub(crate) target: String,
}

/// A mail exchanger (RFC 5321 §5). The host is a valid host name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mx {
    pub(crate) preference: u16,
    pub(crate) host: String,
}

/// The records of one answer.
pub(crate) struct Answer<T> {
    pub(crate) records: Vec<T>,
    /// The resolver validated the answer with DNSSEC (the `AD` flag).
    pub(crate) authenticated: bool,
}

/// Asks DNS-over-HTTPS resolvers, the next one when a resolver cannot be
/// reached.
pub(crate) struct Resolver<'a> {
    fetch: &'a dyn Fetch,
    /// Never empty; every URL has passed [`check`].
    bases: &'a [&'a str],
    /// The resolver the next question goes to: the last one that was
    /// reached. Resolvers before it failed during this lookup.
    current: Cell<usize>,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(fetch: &'a dyn Fetch, bases: &'a [&'a str]) -> Self {
        Self {
            fetch,
            bases,
            current: Cell::new(0),
        }
    }

    /// The SRV records at `name`. `Ok(None)` when there are none, or only
    /// the "service not available" record (target `.`).
    pub(crate) fn srv(&self, name: &str) -> Result<Option<Answer<Srv>>, Unreachable> {
        self.ask(name, &SRV, parse_srv)
    }

    /// The MX records at `name`. `Ok(None)` when there are none, or only a
    /// null MX (RFC 7505).
    pub(crate) fn mx(&self, name: &str) -> Result<Option<Answer<Mx>>, Unreachable> {
        self.ask(name, &MX, parse_mx)
    }

    /// The TXT records at `name`, each with its quoted character strings
    /// joined. `Ok(None)` when there are none.
    pub(crate) fn txt(&self, name: &str) -> Result<Option<Answer<String>>, Unreachable> {
        self.ask(name, &TXT, parse_txt)
    }

    /// Asks the current resolver, and on a failed exchange the ones after
    /// it. The last failure is the error when none can be reached; the
    /// last resolver stays current then, so the next question still tries
    /// something.
    fn ask<T>(
        &self,
        name: &str,
        kind: &Kind,
        parse: fn(&str) -> Option<T>,
    ) -> Result<Option<Answer<T>>, Unreachable> {
        let last = self.bases.len().saturating_sub(1);
        let mut failure = None;
        for (index, base) in self
            .bases
            .iter()
            .enumerate()
            .skip(self.current.get().min(last))
        {
            match self.ask_one(base, name, kind, parse) {
                Err(unreachable) => {
                    failure = Some(unreachable);
                    self.current.set(index.saturating_add(1).min(last));
                }
                answered => {
                    self.current.set(index);
                    return answered;
                }
            }
        }
        failure.map_or(Ok(None), Err)
    }

    fn ask_one<T>(
        &self,
        base: &str,
        name: &str,
        kind: &Kind,
        parse: fn(&str) -> Option<T>,
    ) -> Result<Option<Answer<T>>, Unreachable> {
        let url = format!("{base}?name={}&type={}", percent_encode(name), kind.name);
        let request = Request {
            accept: Some(ACCEPT),
            ..Request::get(&url)
        };
        let Some(response) = self.fetch.send(&request)? else {
            return Ok(None);
        };
        let Some(body) = response.body.as_deref().filter(|_| response.status == 200) else {
            return Ok(None);
        };
        let Ok(reply) = serde_json::from_str::<Reply>(body) else {
            return Ok(None);
        };
        // Anything but NOERROR (NXDOMAIN, SERVFAIL, REFUSED): no records.
        if reply.status != 0 {
            return Ok(None);
        }
        let records: Vec<T> = reply
            .answer
            .unwrap_or_default()
            .iter()
            .filter(|record| record.kind == kind.code)
            .take(MAX_RECORDS)
            .filter_map(|record| parse(&record.data))
            .collect();
        Ok((!records.is_empty()).then_some(Answer {
            records,
            authenticated: reply.authenticated,
        }))
    }
}

#[derive(Deserialize)]
struct Reply {
    #[serde(rename = "Status")]
    status: u32,
    #[serde(rename = "AD", default)]
    authenticated: bool,
    #[serde(rename = "Answer")]
    answer: Option<Vec<Record>>,
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

/// A host name from record data: lower case, no root dot, valid. `None`
/// for the root itself, which both SRV and MX use for "none".
fn target(text: &str) -> Option<String> {
    let host = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
    valid::is_host(&host).then_some(host)
}

/// `priority weight port target`.
fn parse_srv(data: &str) -> Option<Srv> {
    let mut fields = data.split_ascii_whitespace();
    let priority = fields.next()?.parse().ok()?;
    let weight = fields.next()?.parse().ok()?;
    let port = fields
        .next()?
        .parse()
        .ok()
        .filter(|port| valid::is_port(*port))?;
    let target = target(fields.next()?)?;
    fields.next().is_none().then_some(Srv {
        priority,
        weight,
        port,
        target,
    })
}

/// A TXT record: one or more character strings, each quoted and with
/// backslash escapes; a record without quotes is taken as written.
fn parse_txt(data: &str) -> Option<String> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.starts_with('"') {
        return Some(trimmed.to_owned());
    }
    let mut text = String::new();
    let mut chars = trimmed.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                while let Some(inner) = chars.next() {
                    match inner {
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                text.push(escaped);
                            }
                        }
                        '"' => break,
                        other => text.push(other),
                    }
                }
            }
            ch if ch.is_whitespace() => {}
            other => text.push(other),
        }
    }
    (!text.is_empty()).then_some(text)
}

/// `preference host`.
fn parse_mx(data: &str) -> Option<Mx> {
    let mut fields = data.split_ascii_whitespace();
    let preference = fields.next()?.parse().ok()?;
    let host = target(fields.next()?)?;
    fields.next().is_none().then_some(Mx { preference, host })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{RESOLVER, RESOLVERS, Reply as Scripted, Script, doh, doh_at};

    const SECOND: &str = "https://dns.example.org/resolve";

    fn answer(records: &[(u16, &str)], authenticated: bool) -> String {
        let records: Vec<String> = records
            .iter()
            .map(|(kind, data)| {
                format!(r#"{{"name":"x.","type":{kind},"TTL":300,"data":"{data}"}}"#)
            })
            .collect();
        format!(
            r#"{{"Status":0,"AD":{authenticated},"Answer":[{}]}}"#,
            records.join(",")
        )
    }

    #[test]
    fn srv_records_parse_and_carry_the_ad_flag() {
        let script = Script::default().reply(
            &doh("_imaps._tcp.example.org", "SRV"),
            Scripted::Document(answer(
                &[
                    (33, "10 60 993 IMAP.Example.org."),
                    (5, "alias.example.org."),
                ],
                true,
            )),
        );
        let resolver = Resolver::new(&script, RESOLVERS);
        let found = resolver.srv("_imaps._tcp.example.org").unwrap().unwrap();
        assert!(found.authenticated);
        assert_eq!(
            found.records,
            [Srv {
                priority: 10,
                weight: 60,
                port: 993,
                target: "imap.example.org".into()
            }]
        );
        let asked = script.requests();
        assert_eq!(asked.len(), 1);
        assert_eq!(
            asked.first().and_then(|r| r.accept.as_deref()),
            Some(ACCEPT)
        );
    }

    #[test]
    fn txt_records_join_their_quoted_strings() {
        assert_eq!(
            parse_txt(r#""path=/dav/" "part""#).as_deref(),
            Some("path=/dav/part")
        );
        assert_eq!(
            parse_txt(r#""v=spf1 include:example.org ~all""#).as_deref(),
            Some("v=spf1 include:example.org ~all")
        );
        assert_eq!(parse_txt(r#""""#), None);
        assert_eq!(parse_txt("plain").as_deref(), Some("plain"));
    }

    #[test]
    fn mx_records_parse_and_null_mx_is_dropped() {
        let script = Script::default()
            .reply(
                &doh("example.org", "MX"),
                Scripted::Document(answer(
                    &[
                        (15, "20 mx2.example.net."),
                        (15, "10 mx1.example.net."),
                        (15, "0 ."),
                    ],
                    false,
                )),
            )
            .reply(
                &doh("null.example", "MX"),
                Scripted::Document(answer(&[(15, "0 .")], false)),
            );
        let resolver = Resolver::new(&script, RESOLVERS);
        let found = resolver.mx("example.org").unwrap().unwrap();
        assert!(!found.authenticated);
        assert_eq!(found.records.len(), 2);
        assert!(resolver.mx("null.example").unwrap().is_none());
    }

    #[test]
    fn unusable_answers_are_nothing_not_errors() {
        let name = "_imaps._tcp.example.org";
        for body in [
            r#"{"Status":3}"#.to_owned(),
            r#"{"Status":2,"Answer":[]}"#.to_owned(),
            r#"{"Status":0}"#.to_owned(),
            r#"{"Status":0,"Answer":null}"#.to_owned(),
            "<html>captive portal</html>".to_owned(),
            answer(&[(33, "10 60 0 imap.example.org.")], false),
            answer(&[(33, "10 60 993 .")], false),
            answer(&[(33, "10 60 993 imap")], false),
            answer(&[(33, "10 60 993 127.0.0.1")], false),
            answer(&[(33, "10 60 70000 imap.example.org.")], false),
            answer(&[(33, "10 60 993 imap.example.org. extra")], false),
            answer(&[(33, "10 60 993")], false),
            answer(&[(15, "10 mx.example.org.")], false),
        ] {
            let script =
                Script::default().reply(&doh(name, "SRV"), Scripted::Document(body.clone()));
            let resolver = Resolver::new(&script, RESOLVERS);
            assert!(resolver.srv(name).unwrap().is_none(), "{body}");
        }
        let script = Script::default().reply(&doh(name, "SRV"), Scripted::Nothing);
        let resolver = Resolver::new(&script, RESOLVERS);
        assert!(resolver.srv(name).unwrap().is_none());
    }

    #[test]
    fn a_resolver_that_cannot_be_reached_is_an_error() {
        let script = Script::default();
        let resolver = Resolver::new(&script, RESOLVERS);
        let error = resolver.srv("_imaps._tcp.example.org").err().unwrap();
        assert!(error.to_string().contains("connection refused"), "{error}");
    }

    #[test]
    fn an_unreachable_resolver_hands_over_to_the_next_and_the_lookup_stays_there() {
        let (first, second) = ("_imaps._tcp.example.org", "_imap._tcp.example.org");
        let reply = |data: &str| Scripted::Document(answer(&[(33, data)], false));
        let script = Script::default()
            .reply(
                &doh_at(SECOND, first, "SRV"),
                reply("0 1 993 imap.example.org."),
            )
            .reply(
                &doh_at(SECOND, second, "SRV"),
                reply("0 1 143 imap.example.org."),
            );
        let bases = [RESOLVER, SECOND];
        let resolver = Resolver::new(&script, &bases);

        let found = resolver.srv(first).unwrap().unwrap();
        assert_eq!(found.records.first().map(|record| record.port), Some(993));
        let found = resolver.srv(second).unwrap().unwrap();
        assert_eq!(found.records.first().map(|record| record.port), Some(143));
        // The first resolver was tried once; the second question went
        // straight to the resolver that had answered.
        assert_eq!(
            script.asked(),
            [
                doh_at(RESOLVER, first, "SRV"),
                doh_at(SECOND, first, "SRV"),
                doh_at(SECOND, second, "SRV"),
            ]
        );
    }

    #[test]
    fn a_resolver_that_answers_is_believed_even_when_it_has_nothing() {
        let name = "_imaps._tcp.example.org";
        let script = Script::default()
            .reply(
                &doh_at(RESOLVER, name, "SRV"),
                Scripted::Document(r#"{"Status":3}"#.into()),
            )
            .reply(
                &doh_at(SECOND, name, "SRV"),
                Scripted::Document(answer(&[(33, "0 1 993 imap.example.org.")], false)),
            );
        let bases = [RESOLVER, SECOND];
        let resolver = Resolver::new(&script, &bases);
        assert!(resolver.srv(name).unwrap().is_none());
        assert_eq!(script.asked(), [doh_at(RESOLVER, name, "SRV")]);
    }

    #[test]
    fn with_every_resolver_down_the_error_is_the_last_ones_and_the_last_is_retried() {
        let (first, second) = ("_imaps._tcp.example.org", "_imap._tcp.example.org");
        let script = Script::default();
        let bases = [RESOLVER, SECOND];
        let resolver = Resolver::new(&script, &bases);
        let error = resolver.srv(first).err().unwrap();
        assert!(error.url.starts_with(SECOND), "{error}");
        assert!(resolver.srv(second).is_err());
        assert_eq!(
            script.asked(),
            [
                doh_at(RESOLVER, first, "SRV"),
                doh_at(SECOND, first, "SRV"),
                doh_at(SECOND, second, "SRV"),
            ]
        );
    }

    #[test]
    fn at_most_a_bounded_number_of_records_are_read() {
        let many: Vec<(u16, String)> = (0..100)
            .map(|index| (33, format!("{index} 0 993 imap{index}.example.org.")))
            .collect();
        let borrowed: Vec<(u16, &str)> = many.iter().map(|(k, d)| (*k, d.as_str())).collect();
        let script = Script::default().reply(
            &doh("_imaps._tcp.example.org", "SRV"),
            Scripted::Document(answer(&borrowed, false)),
        );
        let resolver = Resolver::new(&script, RESOLVERS);
        let found = resolver.srv("_imaps._tcp.example.org").unwrap().unwrap();
        assert_eq!(found.records.len(), MAX_RECORDS);
    }

    #[test]
    fn only_https_resolvers_without_a_query_are_accepted() {
        assert!(check("https://cloudflare-dns.com/dns-query").is_ok());
        assert!(check("https://dns.google/resolve").is_ok());
        assert!(check("https://dns.example.org:8443/q").is_ok());
        for bad in [
            "http://dns.example.org/q",
            "https://dns.example.org/q?x=1",
            "https://user@dns.example.org/q",
            "dns.example.org",
            "",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }
}
