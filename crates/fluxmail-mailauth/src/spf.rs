//! SPF (RFC 7208) evaluated here: `check_host()` over the engine's DNS
//! abstraction, and the glue that finds the address a message was
//! delivered from.
//!
//! The evaluator implements every mechanism (`all`, `include`, `a`, `mx`,
//! `ptr`, `ip4`, `ip6`, `exists`), both modifiers (`redirect`, `exp`) and
//! unknown ones (ignored), macro expansion (section 7), the limit of 10
//! terms that query DNS (section 4.6.4), the limit of 2 void lookups, the
//! 10 names `mx` and `ptr` look at, and the seven results.
//!
//! A mail client is not the SMTP server that took the message, so the
//! connection has to be recovered from the message ([`message`]): the
//! `Received` field of the border server of the account's receiving
//! infrastructure names the client's address and `HELO` name, and the
//! `Return-Path` the final delivery added names the envelope sender. The
//! rule for finding them is in [`crate::received`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use fluxmail_proto::{SpfCheck, SpfIdentity, SpfVerdict};

use crate::canon::Message;
use crate::dkim::{dns_name, same_or_subdomain};
use crate::net::Dns;
use crate::received::{self, ReturnPath};

/// Terms that cause DNS queries: `include`, `a`, `mx`, `ptr`, `exists` and
/// `redirect` (RFC 7208 section 4.6.4).
const MAX_LOOKUPS: u32 = 10;
/// Lookups that found nothing, past which the record is refused (section
/// 4.6.4).
const MAX_VOID_LOOKUPS: u32 = 2;
/// How many `MX` names one `mx` mechanism may resolve (section 4.6.4).
const MAX_MX_NAMES: usize = 10;
/// How many `PTR` names one validation looks at (section 5.5).
const MAX_PTR_NAMES: usize = 10;
/// The longest domain name there is.
const MAX_NAME: usize = 253;

/// What `check_host()` is asked about.
pub(crate) struct Subject<'a> {
    /// The address the message came from.
    pub(crate) ip: IpAddr,
    /// The `HELO`/`EHLO` name (`%{h}`); empty when unknown.
    pub(crate) helo: &'a str,
    /// The envelope sender: `local@domain`. Without a local part,
    /// `postmaster` stands in; for an empty sender the caller gives
    /// `postmaster@<helo>` (section 2.4).
    pub(crate) sender: &'a str,
    /// The name of the checking host (`%{r}`).
    pub(crate) receiver: &'a str,
    /// Seconds since the Unix epoch (`%{t}`).
    pub(crate) now: u64,
}

/// The answer of `check_host()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Evaluation {
    pub(crate) verdict: SpfVerdict,
    /// The explanation (`exp=`) of a `Fail`, when the domain has a valid one.
    pub(crate) explanation: Option<String>,
}

/// Runs `check_host()` (RFC 7208 section 4) for `subject`.
pub(crate) fn check_host(dns: &dyn Dns, subject: &Subject<'_>) -> Evaluation {
    let (local, domain) = match subject.sender.rsplit_once('@') {
        Some((local, domain)) => (local, domain),
        None => ("", subject.sender),
    };
    let local = if local.is_empty() {
        "postmaster"
    } else {
        local
    };
    let none = Evaluation {
        verdict: SpfVerdict::None,
        explanation: None,
    };
    // Section 4.3: a domain that is not a multi-label domain name ends the
    // check with `None`.
    let Some(domain) = initial_domain(domain) else {
        return none;
    };
    let mut run = Run {
        dns,
        ip: unmap(subject.ip),
        helo: subject.helo,
        local,
        sender_domain: &domain,
        receiver: subject.receiver,
        now: subject.now,
        lookups: 0,
        voids: 0,
        validated: None,
    };
    match run.evaluate(&domain, true) {
        Ok(Some(outcome)) => Evaluation {
            verdict: outcome.verdict,
            explanation: outcome.explanation,
        },
        Ok(None) => none,
        Err(fault) => Evaluation {
            verdict: fault.verdict(),
            explanation: None,
        },
    }
}

/// An IPv4-mapped IPv6 address is evaluated as the IPv4 address it wraps.
fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

/// The sender's domain when it can be checked: a multi-label domain name of
/// valid labels.
fn initial_domain(domain: &str) -> Option<String> {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    (domain.contains('.') && domain.len() <= MAX_NAME && dns_name(domain))
        .then(|| domain.to_owned())
}

/// The name as `Dns` wants it: lowercase, with the trailing dot; `None` when
/// it is no valid domain name (a lookup for it would find nothing).
fn query_name(name: &str) -> Option<String> {
    let name = name.strip_suffix('.').unwrap_or(name);
    (!name.is_empty() && name.len() <= MAX_NAME && dns_name(name))
        .then(|| format!("{}.", name.to_ascii_lowercase()))
}

/// Why evaluation stops short of a verdict a directive gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Temp,
    Perm,
}

impl Fault {
    fn verdict(self) -> SpfVerdict {
        match self {
            Self::Temp => SpfVerdict::TempError,
            Self::Perm => SpfVerdict::PermError,
        }
    }
}

struct Outcome {
    verdict: SpfVerdict,
    explanation: Option<String>,
}

struct Run<'a> {
    dns: &'a dyn Dns,
    ip: IpAddr,
    helo: &'a str,
    local: &'a str,
    sender_domain: &'a str,
    receiver: &'a str,
    now: u64,
    lookups: u32,
    voids: u32,
    /// The names `ip` reverses to that resolve back to it (section 5.5),
    /// worked out once.
    validated: Option<Vec<String>>,
}

impl Run<'_> {
    /// Evaluates the record of `domain`. `None`: it publishes none.
    /// `explain` asks for the explanation of a failure.
    fn evaluate(&mut self, domain: &str, explain: bool) -> Result<Option<Outcome>, Fault> {
        let Some(text) = self.fetch(domain)? else {
            return Ok(None);
        };
        let record = parse_record(&text).ok_or(Fault::Perm)?;
        for directive in &record.directives {
            if self.matches(&directive.mechanism, domain)? {
                let verdict = directive.qualifier.verdict();
                let explanation = (explain && verdict == SpfVerdict::Fail)
                    .then(|| self.explain(record.exp.as_ref(), domain))
                    .flatten();
                return Ok(Some(Outcome {
                    verdict,
                    explanation,
                }));
            }
        }
        if let Some(target) = &record.redirect {
            self.count_lookup()?;
            let name = self.domain_of(target, domain);
            return self.evaluate(&name, explain)?.map(Some).ok_or(Fault::Perm);
        }
        Ok(Some(Outcome {
            verdict: SpfVerdict::Neutral,
            explanation: None,
        }))
    }

    /// The one SPF record at `domain` (section 4.5).
    fn fetch(&self, domain: &str) -> Result<Option<String>, Fault> {
        let Some(name) = query_name(domain) else {
            return Ok(None);
        };
        let records = self.dns.txt(&name).map_err(|_| Fault::Temp)?;
        let mut spf = records.into_iter().filter(|record| is_spf(record));
        let first = spf.next();
        if spf.next().is_some() {
            return Err(Fault::Perm);
        }
        Ok(first)
    }

    fn count_lookup(&mut self) -> Result<(), Fault> {
        self.lookups += 1;
        if self.lookups > MAX_LOOKUPS {
            return Err(Fault::Perm);
        }
        Ok(())
    }

    fn void(&mut self) -> Result<(), Fault> {
        self.voids += 1;
        if self.voids > MAX_VOID_LOOKUPS {
            return Err(Fault::Perm);
        }
        Ok(())
    }

    fn matches(&mut self, mechanism: &Mechanism, domain: &str) -> Result<bool, Fault> {
        match mechanism {
            Mechanism::All => Ok(true),
            Mechanism::Ip4(network, prefix) => Ok(match self.ip {
                IpAddr::V4(ip) => in_v4(ip, *network, *prefix),
                IpAddr::V6(_) => false,
            }),
            Mechanism::Ip6(network, prefix) => Ok(match self.ip {
                IpAddr::V6(ip) => in_v6(ip, *network, *prefix),
                IpAddr::V4(_) => false,
            }),
            Mechanism::Include(spec) => {
                self.count_lookup()?;
                let name = self.domain_of(spec, domain);
                let outcome = self.evaluate(&name, false)?.ok_or(Fault::Perm)?;
                match outcome.verdict {
                    SpfVerdict::Pass => Ok(true),
                    SpfVerdict::Fail | SpfVerdict::SoftFail | SpfVerdict::Neutral => Ok(false),
                    SpfVerdict::TempError => Err(Fault::Temp),
                    SpfVerdict::PermError | SpfVerdict::None => Err(Fault::Perm),
                }
            }
            Mechanism::A(spec, cidr) => {
                self.count_lookup()?;
                let name = self.target(spec.as_ref(), domain);
                let found = self.addresses(&name, true)?;
                Ok(found.iter().any(|address| self.in_cidr(*address, *cidr)))
            }
            Mechanism::Mx(spec, cidr) => {
                self.count_lookup()?;
                let name = self.target(spec.as_ref(), domain);
                let Some(query) = query_name(&name) else {
                    self.void()?;
                    return Ok(false);
                };
                let exchangers = self.dns.mx(&query).map_err(|_| Fault::Temp)?;
                if exchangers.is_empty() {
                    self.void()?;
                    return Ok(false);
                }
                if exchangers.len() > MAX_MX_NAMES {
                    return Err(Fault::Perm);
                }
                for exchanger in exchangers.iter().filter(|name| !name.is_empty()) {
                    let found = self.addresses(exchanger, false)?;
                    if found.iter().any(|address| self.in_cidr(*address, *cidr)) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Mechanism::Ptr(spec) => {
                self.count_lookup()?;
                let name = self.target(spec.as_ref(), domain);
                let name = name.to_ascii_lowercase();
                Ok(self
                    .validated_names()
                    .iter()
                    .any(|validated| same_or_subdomain(validated, &name)))
            }
            Mechanism::Exists(spec) => {
                self.count_lookup()?;
                let name = self.domain_of(spec, domain);
                let Some(query) = query_name(&name) else {
                    self.void()?;
                    return Ok(false);
                };
                // Always the A record, even for an IPv6 client.
                let found = self.dns.a(&query).map_err(|_| Fault::Temp)?;
                if found.is_empty() {
                    self.void()?;
                }
                Ok(!found.is_empty())
            }
        }
    }

    /// The addresses at `name`, of the family of the client. `count_void`:
    /// an empty answer counts against the void lookup limit.
    fn addresses(&mut self, name: &str, count_void: bool) -> Result<Vec<IpAddr>, Fault> {
        let Some(query) = query_name(name) else {
            if count_void {
                self.void()?;
            }
            return Ok(Vec::new());
        };
        let found: Vec<IpAddr> = match self.ip {
            IpAddr::V4(_) => self
                .dns
                .a(&query)
                .map_err(|_| Fault::Temp)?
                .into_iter()
                .map(IpAddr::V4)
                .collect(),
            IpAddr::V6(_) => self
                .dns
                .aaaa(&query)
                .map_err(|_| Fault::Temp)?
                .into_iter()
                .map(IpAddr::V6)
                .collect(),
        };
        if found.is_empty() && count_void {
            self.void()?;
        }
        Ok(found)
    }

    fn in_cidr(&self, address: IpAddr, cidr: Cidr) -> bool {
        match (self.ip, address) {
            (IpAddr::V4(ip), IpAddr::V4(network)) => in_v4(ip, network, cidr.v4),
            (IpAddr::V6(ip), IpAddr::V6(network)) => in_v6(ip, network, cidr.v6),
            _ => false,
        }
    }

    /// The names `ip` reverses to that resolve back to it (RFC 7208 section
    /// 5.5): at most 10 are looked at, and one whose lookup fails is
    /// skipped.
    fn validated_names(&mut self) -> Vec<String> {
        if let Some(names) = &self.validated {
            return names.clone();
        }
        let reverse = self.dns.ptr(self.ip).unwrap_or_default();
        let mut names = Vec::new();
        for name in reverse.iter().take(MAX_PTR_NAMES) {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            let Some(query) = query_name(&name) else {
                continue;
            };
            let resolves = match self.ip {
                IpAddr::V4(ip) => self.dns.a(&query).is_ok_and(|found| found.contains(&ip)),
                IpAddr::V6(ip) => self.dns.aaaa(&query).is_ok_and(|found| found.contains(&ip)),
            };
            if resolves {
                names.push(name);
            }
        }
        self.validated = Some(names.clone());
        names
    }

    /// The `%{p}` macro: the validated name that is `domain` or below it,
    /// else any validated name, else `unknown` (section 7.3).
    fn validated_domain(&mut self, domain: &str) -> String {
        let names = self.validated_names();
        let domain = domain.to_ascii_lowercase();
        names
            .iter()
            .find(|name| **name == domain)
            .or_else(|| names.iter().find(|name| same_or_subdomain(name, &domain)))
            .or_else(|| names.first())
            .cloned()
            .unwrap_or_else(|| "unknown".to_owned())
    }

    /// The domain a mechanism with an optional domain-spec looks at.
    fn target(&mut self, spec: Option<&MacroString>, domain: &str) -> String {
        match spec {
            Some(spec) => self.domain_of(spec, domain),
            None => domain.to_owned(),
        }
    }

    /// Expands a domain-spec; a result longer than 253 characters loses
    /// labels on the left (section 7.3), and a trailing dot is dropped.
    fn domain_of(&mut self, spec: &MacroString, domain: &str) -> String {
        let mut name = self.expand(spec, domain);
        while name.len() > MAX_NAME {
            match name.split_once('.') {
                Some((_, rest)) => name = rest.to_owned(),
                None => break,
            }
        }
        name.strip_suffix('.').map_or(name.clone(), str::to_owned)
    }

    /// The explanation of a `Fail` (section 6.2). Any trouble leaves the
    /// receiver with its own text, as the RFC asks.
    fn explain(&mut self, exp: Option<&MacroString>, domain: &str) -> Option<String> {
        let name = self.domain_of(exp?, domain);
        let query = query_name(&name)?;
        let records = self.dns.txt(&query).ok()?;
        let [record] = records.as_slice() else {
            return None;
        };
        if !record.is_ascii() {
            return None;
        }
        let (text, _) = parse_macros(record, true)?;
        Some(self.expand(&text, domain))
    }

    fn expand(&mut self, text: &MacroString, domain: &str) -> String {
        let mut output = String::new();
        for piece in &text.0 {
            match piece {
                Piece::Literal(literal) => output.push_str(literal),
                Piece::Macro(item) => {
                    let value = self.value(item.letter, domain);
                    let value = item.transform(&value);
                    if item.escape {
                        output.push_str(&escape(&value));
                    } else {
                        output.push_str(&value);
                    }
                }
            }
        }
        output
    }

    fn value(&mut self, letter: char, domain: &str) -> String {
        match letter {
            's' => format!("{}@{}", self.local, self.sender_domain),
            'l' => self.local.to_owned(),
            'o' => self.sender_domain.to_owned(),
            'd' => domain.to_owned(),
            'i' => dotted(self.ip),
            'p' => self.validated_domain(domain),
            'h' => {
                if self.helo.is_empty() {
                    "unknown".to_owned()
                } else {
                    self.helo.to_owned()
                }
            }
            'c' => self.ip.to_string(),
            'r' => {
                if self.receiver.is_empty() {
                    "unknown".to_owned()
                } else {
                    self.receiver.to_owned()
                }
            }
            't' => self.now.to_string(),
            // 'v'
            _ => match self.ip {
                IpAddr::V4(_) => "in-addr".to_owned(),
                IpAddr::V6(_) => "ip6".to_owned(),
            },
        }
    }
}

/// `%{i}`: the dotted decimal of an IPv4 address, the dot-separated
/// upper-case nibbles of an IPv6 address (RFC 7208 section 7.3).
fn dotted(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => ip
            .octets()
            .iter()
            .flat_map(|byte| [byte >> 4, byte & 0x0f])
            .map(|nibble| format!("{nibble:X}"))
            .collect::<Vec<_>>()
            .join("."),
    }
}

/// Percent-encodes everything but the unreserved characters (section 7.3,
/// upper-case macro letters).
fn escape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn in_v4(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32_u32.saturating_sub(u32::from(prefix)))
        .unwrap_or(0);
    u32::from(ip) & mask == u32::from(network) & mask
}

fn in_v6(ip: Ipv6Addr, network: Ipv6Addr, prefix: u8) -> bool {
    let mask = u128::MAX
        .checked_shl(128_u32.saturating_sub(u32::from(prefix)))
        .unwrap_or(0);
    u128::from(ip) & mask == u128::from(network) & mask
}

// ------------------------------------------------------------- records

/// A record starts with `v=spf1`, followed by a space or the end
/// (section 4.5).
fn is_spf(record: &str) -> bool {
    let Some((version, rest)) = record.split_at_checked(6) else {
        return false;
    };
    version.eq_ignore_ascii_case("v=spf1") && rest.chars().next().is_none_or(|next| next == ' ')
}

struct Record {
    directives: Vec<Directive>,
    redirect: Option<MacroString>,
    exp: Option<MacroString>,
}

struct Directive {
    qualifier: Qualifier,
    mechanism: Mechanism,
}

#[derive(Clone, Copy)]
enum Qualifier {
    Pass,
    Fail,
    SoftFail,
    Neutral,
}

impl Qualifier {
    fn verdict(self) -> SpfVerdict {
        match self {
            Self::Pass => SpfVerdict::Pass,
            Self::Fail => SpfVerdict::Fail,
            Self::SoftFail => SpfVerdict::SoftFail,
            Self::Neutral => SpfVerdict::Neutral,
        }
    }
}

/// The prefix lengths of `a` and `mx` (`dual-cidr-length`).
#[derive(Clone, Copy)]
struct Cidr {
    v4: u8,
    v6: u8,
}

enum Mechanism {
    All,
    Include(MacroString),
    A(Option<MacroString>, Cidr),
    Mx(Option<MacroString>, Cidr),
    Ptr(Option<MacroString>),
    Ip4(Ipv4Addr, u8),
    Ip6(Ipv6Addr, u8),
    Exists(MacroString),
}

/// Reads a whole record; `None` is a syntax error (a `permerror`).
fn parse_record(text: &str) -> Option<Record> {
    if !text.is_ascii() {
        return None;
    }
    // Terms are separated by spaces and by nothing else.
    let mut terms = text.split(' ').filter(|term| !term.is_empty());
    terms
        .next()
        .filter(|version| version.eq_ignore_ascii_case("v=spf1"))?;
    let mut record = Record {
        directives: Vec::new(),
        redirect: None,
        exp: None,
    };
    for term in terms {
        if let Some((name, value)) = term.split_once('=')
            && modifier_name(name)
        {
            match name.to_ascii_lowercase().as_str() {
                "redirect" => {
                    if record.redirect.replace(domain_spec(value)?).is_some() {
                        return None;
                    }
                }
                "exp" => {
                    if record.exp.replace(domain_spec(value)?).is_some() {
                        return None;
                    }
                }
                _ => {
                    parse_macros(value, false)?;
                }
            }
        } else {
            record.directives.push(directive(term)?);
        }
    }
    Some(record)
}

fn modifier_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

fn directive(term: &str) -> Option<Directive> {
    let mut chars = term.chars();
    let (qualifier, rest) = match chars.next()? {
        '+' => (Qualifier::Pass, chars.as_str()),
        '-' => (Qualifier::Fail, chars.as_str()),
        '~' => (Qualifier::SoftFail, chars.as_str()),
        '?' => (Qualifier::Neutral, chars.as_str()),
        _ => (Qualifier::Pass, term),
    };
    let end = rest.find([':', '/']).unwrap_or(rest.len());
    let (name, argument) = rest.split_at_checked(end)?;
    let argument_spec = argument.strip_prefix(':');
    let mechanism = match name.to_ascii_lowercase().as_str() {
        "all" if argument.is_empty() => Mechanism::All,
        "include" => Mechanism::Include(domain_spec(argument_spec?)?),
        "exists" => Mechanism::Exists(domain_spec(argument_spec?)?),
        "a" | "mx" => {
            let (spec, cidr) = match argument_spec {
                Some(argument) => {
                    let (spec, cidr) = split_cidr(argument);
                    (Some(domain_spec(spec)?), cidr)
                }
                None => (None, argument),
            };
            let cidr = dual_cidr(cidr)?;
            if name.eq_ignore_ascii_case("a") {
                Mechanism::A(spec, cidr)
            } else {
                Mechanism::Mx(spec, cidr)
            }
        }
        "ptr" => match argument {
            "" => Mechanism::Ptr(None),
            _ => Mechanism::Ptr(Some(domain_spec(argument_spec?)?)),
        },
        "ip4" => {
            let (network, prefix) = match argument_spec?.split_once('/') {
                Some((network, prefix)) => (network, Some(prefix)),
                None => (argument_spec?, None),
            };
            let prefix = match prefix {
                Some(prefix) => cidr_length(prefix, 32)?,
                None => 32,
            };
            Mechanism::Ip4(network.parse().ok()?, prefix)
        }
        "ip6" => {
            let (network, prefix) = match argument_spec?.split_once('/') {
                Some((network, prefix)) => (network, Some(prefix)),
                None => (argument_spec?, None),
            };
            let prefix = match prefix {
                Some(prefix) => cidr_length(prefix, 128)?,
                None => 128,
            };
            Mechanism::Ip6(network.parse().ok()?, prefix)
        }
        _ => return None,
    };
    Some(Directive {
        qualifier,
        mechanism,
    })
}

/// Splits a domain-spec from the `/cidr` after it: at the first `/` outside a
/// `%{...}` from which the rest is a dual CIDR length. A `/` that starts
/// anything else belongs to the domain-spec (`a:foo/bar.example.com`).
fn split_cidr(argument: &str) -> (&str, &str) {
    let mut inside = false;
    let mut previous = '\0';
    for (at, ch) in argument.char_indices() {
        match ch {
            '{' if previous == '%' => inside = true,
            '}' => inside = false,
            '/' if !inside => {
                if let Some((spec, cidr)) = argument.split_at_checked(at)
                    && dual_cidr(cidr).is_some()
                {
                    return (spec, cidr);
                }
            }
            _ => {}
        }
        previous = ch;
    }
    (argument, "")
}

/// `[ "/" ip4-cidr-length ] [ "/" "/" ip6-cidr-length ]`
fn dual_cidr(text: &str) -> Option<Cidr> {
    let mut cidr = Cidr { v4: 32, v6: 128 };
    let mut rest = text;
    if let Some(after) = rest.strip_prefix('/')
        && !after.starts_with('/')
    {
        let end = after.find('/').unwrap_or(after.len());
        let (length, tail) = after.split_at_checked(end)?;
        cidr.v4 = cidr_length(length, 32)?;
        rest = tail;
    }
    if let Some(length) = rest.strip_prefix("//") {
        cidr.v6 = cidr_length(length, 128)?;
        rest = "";
    }
    rest.is_empty().then_some(cidr)
}

/// A prefix length: decimal digits without a leading zero, at most `max`.
fn cidr_length(text: &str, max: u8) -> Option<u8> {
    if text.is_empty()
        || !text.bytes().all(|byte| byte.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok().filter(|length| *length <= max)
}

// -------------------------------------------------------------- macros

/// A macro-string (section 7.1), parsed.
struct MacroString(Vec<Piece>);

enum Piece {
    Literal(String),
    Macro(Macro),
}

struct Macro {
    /// Lowercase: `s l o d i p h c r t v`.
    letter: char,
    /// The letter was upper case: percent-encode the value.
    escape: bool,
    /// Keep this many right-hand parts.
    keep: Option<usize>,
    reverse: bool,
    delimiters: String,
}

impl Macro {
    /// Splits at the delimiters, reverses, keeps the right-hand parts and
    /// joins with dots (section 7.3).
    fn transform(&self, value: &str) -> String {
        if self.keep.is_none() && !self.reverse && self.delimiters.is_empty() {
            return value.to_owned();
        }
        let delimiters = if self.delimiters.is_empty() {
            "."
        } else {
            &self.delimiters
        };
        let mut parts: Vec<&str> = value.split(|ch| delimiters.contains(ch)).collect();
        if self.reverse {
            parts.reverse();
        }
        let skip = self.keep.map_or(0, |keep| parts.len().saturating_sub(keep));
        parts.into_iter().skip(skip).collect::<Vec<_>>().join(".")
    }
}

/// A `domain-spec`: a macro-string that ends in a macro or in `.toplabel`.
fn domain_spec(text: &str) -> Option<MacroString> {
    let (spec, ends_with_macro) = parse_macros(text, false)?;
    (ends_with_macro || domain_end(text)).then_some(spec)
}

/// `"." toplabel [ "." ]`
fn domain_end(text: &str) -> bool {
    let text = text.strip_suffix('.').unwrap_or(text);
    text.rsplit_once('.')
        .is_some_and(|(_, label)| toplabel(label))
}

/// `( *alphanum ALPHA *alphanum ) / ( 1*alphanum "-" *( alphanum / "-" )
/// alphanum )`
fn toplabel(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
        && (label.bytes().any(|byte| byte.is_ascii_alphabetic()) || label.contains('-'))
}

/// Reads a macro-string; `explain` allows the macros only an explanation
/// may use (`c`, `r`, `t`) and spaces. The flag tells whether it ends with a
/// `macro-expand`.
fn parse_macros(text: &str, explain: bool) -> Option<(MacroString, bool)> {
    let mut pieces = Vec::new();
    let mut literal = String::new();
    let mut ends_with_macro = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            if !(ch.is_ascii_graphic() || (explain && ch == ' ')) {
                return None;
            }
            literal.push(ch);
            ends_with_macro = false;
            continue;
        }
        ends_with_macro = true;
        match chars.next()? {
            '%' => literal.push('%'),
            '_' => literal.push(' '),
            '-' => literal.push_str("%20"),
            '{' => {
                let letter = chars.next()?;
                let lower = letter.to_ascii_lowercase();
                if !matches!(lower, 's' | 'l' | 'o' | 'd' | 'i' | 'p' | 'h' | 'v')
                    && !(explain && matches!(lower, 'c' | 'r' | 't'))
                {
                    return None;
                }
                let mut digits = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    digits.push(digit);
                }
                let keep = if digits.is_empty() {
                    None
                } else {
                    // Zero parts is not a number of parts.
                    Some(digits.parse::<usize>().ok().filter(|keep| *keep > 0)?)
                };
                let reverse = chars.next_if(|ch| ch.eq_ignore_ascii_case(&'r')).is_some();
                let mut delimiters = String::new();
                while let Some(delimiter) =
                    chars.next_if(|ch| matches!(ch, '.' | '-' | '+' | ',' | '/' | '_' | '='))
                {
                    delimiters.push(delimiter);
                }
                if chars.next()? != '}' {
                    return None;
                }
                if !literal.is_empty() {
                    pieces.push(Piece::Literal(std::mem::take(&mut literal)));
                }
                pieces.push(Piece::Macro(Macro {
                    letter: lower,
                    escape: letter.is_ascii_uppercase(),
                    keep,
                    reverse,
                    delimiters,
                }));
            }
            _ => return None,
        }
    }
    if !literal.is_empty() {
        pieces.push(Piece::Literal(literal));
    }
    Some((MacroString(pieces), ends_with_macro))
}

// ------------------------------------------------------------- message

/// The SPF check of a received message: the connection is read from the
/// receiving block of the message (see [`crate::received`]). `None` when it
/// cannot be told which address delivered the message or from whom.
pub(crate) fn message(
    message: &Message<'_>,
    receiving: &[String],
    dns: &dyn Dns,
    now: u64,
) -> Option<SpfCheck> {
    let confirm = |name: &str, ip: IpAddr| {
        let name = format!("{name}.");
        match unmap(ip) {
            IpAddr::V4(ip) => dns.a(&name).map(|found| found.contains(&ip)),
            IpAddr::V6(ip) => dns.aaaa(&name).map(|found| found.contains(&ip)),
        }
        .ok()
    };
    let border = received::block(message, receiving, &confirm).border?;
    let (identity, sender, domain) = match border.return_path? {
        ReturnPath::Address(address) => {
            let (_, domain) = address.rsplit_once('@')?;
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            (SpfIdentity::MailFrom, address, domain)
        }
        ReturnPath::Null => {
            let helo = border.helo.as_deref()?;
            let domain = helo.trim_end_matches('.').to_ascii_lowercase();
            (SpfIdentity::Helo, format!("postmaster@{helo}"), domain)
        }
    };
    let receiver = receiving.first().map_or("", String::as_str);
    let evaluation = check_host(
        dns,
        &Subject {
            ip: border.ip,
            helo: border.helo.as_deref().unwrap_or(""),
            sender: &sender,
            receiver,
            now,
        },
    );
    Some(SpfCheck {
        result: evaluation.verdict,
        identity,
        domain,
        client_ip: border.ip,
        helo: border.helo,
        explanation: evaluation.explanation,
    })
}

#[cfg(test)]
mod tests;
