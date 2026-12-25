//! The receiving block of a message: the header fields the account's own
//! infrastructure wrote. It tells which `Authentication-Results` to believe,
//! on which connection the border server accepted the message, from which
//! envelope sender, and when.
//!
//! Servers prepend what they write, so the block starts at the top. Where it
//! ends cannot be read from the `by` hosts alone: a sender may write
//! `Received` fields that name the infrastructure's hosts below the genuine
//! ones. The block therefore ends at the first `Received` field that does not
//! prove the message came from *inside* the infrastructure, because whatever
//! is below a field that records an outside client was written by that client.
//! A hop is internal when
//!
//! - its client has a private, loopback or link-local address, or the hop is
//!   an LMTP delivery (RFC 2033 keeps LMTP off the open network);
//! - it is `by` an address and names no client, as Gmail labels its internal
//!   hops, or Postfix marks it as submitted by a local user;
//! - it is a hop between Exchange Online servers, which have public addresses
//!   (see [`exchange_online`]);
//! - the client gives the name of a host of the infrastructure and DNS
//!   confirms that this name has the client's address. The name alone proves
//!   nothing: anyone can say it in `HELO`.
//!
//! The field that ends the block belongs to it when its `by` is a host of the
//! infrastructure (by organizational domain) or an address: it is the border
//! field, whose `from` clause names the outside client. A field `by` any other
//! host was written upstream.
//!
//! The `Return-Path` that counts is the topmost one above the border field. A
//! delivery agent prepends it when it hands the message to the mailbox; one
//! below the border field was written by the sender.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use mail_parser::DateTime;

use crate::canon::Message;
use crate::dkim::dns_name;
use crate::results::{By, Infrastructure, organizational_domain, received_by, strip_comments};

/// Gmail's border server. Unlike other servers it writes its
/// `Authentication-Results` below its own `Received` field, on every message
/// it accepts.
pub(crate) const GOOGLE_MX: &str = "mx.google.com";

/// The servers that take mail from Gmail's own users. They write their
/// `Received` field on the copy kept of a sent message; a message Gmail
/// delivers carries further ones.
const GOOGLE_SUBMISSION: [&str; 2] = ["smtp.gmail.com", "gmailapi.google.com"];

/// Whether a mail server received the message. A copy that never travelled
/// has no `Received` field. One of any other host counts as an arrival: a
/// forgery must not pass for the person's own copy.
pub(crate) fn arrived(message: &Message<'_>, receiving: &[String]) -> bool {
    let gmail = Infrastructure::new(receiving).owns("gmail.com");
    message
        .headers
        .iter()
        .filter(|field| field.is("Received"))
        .any(|field| {
            let By::Host(host) = received_by(field.value) else {
                return true;
            };
            let host = host.trim_end_matches('.');
            !(gmail
                && GOOGLE_SUBMISSION
                    .iter()
                    .any(|submission| host.eq_ignore_ascii_case(submission)))
        })
}

/// The envelope sender a delivery recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReturnPath {
    /// `<local@domain>`.
    Address(String),
    /// `<>`: a bounce.
    Null,
}

/// The connection the border server accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Border {
    pub(crate) ip: IpAddr,
    /// The `HELO`/`EHLO` name the client said; none when the field gives an
    /// address literal or nothing.
    pub(crate) helo: Option<String>,
    pub(crate) return_path: Option<ReturnPath>,
}

/// Whether DNS gives the host of that name that address; `None` when it could
/// not be asked.
pub(crate) type Confirm<'a> = dyn Fn(&str, IpAddr) -> Option<bool> + 'a;

/// A [`Confirm`] for callers that make no DNS lookup.
pub(crate) fn unconfirmed(_: &str, _: IpAddr) -> Option<bool> {
    None
}

/// What the receiving infrastructure wrote on a message.
#[derive(Default)]
pub(crate) struct Block<'a> {
    /// The `Authentication-Results` fields inside the block, top to bottom.
    pub(crate) reports: Vec<&'a [u8]>,
    /// The first `Authentication-Results` below a border field that
    /// [`GOOGLE_MX`] wrote. It is Gmail's only if it says so.
    pub(crate) google_report: Option<&'a [u8]>,
    /// The lowest `Received` field of the block.
    lowest: Option<&'a [u8]>,
    pub(crate) border: Option<Border>,
}

impl Block<'_> {
    /// When the infrastructure received the message, in seconds since the
    /// Unix epoch.
    pub(crate) fn received_at(&self) -> Option<u64> {
        let text = strip_comments(std::str::from_utf8(self.lowest?).ok()?);
        let (_, date) = text.rsplit_once(';')?;
        let date = date.split_whitespace().collect::<Vec<_>>().join(" ");
        let date = DateTime::parse_rfc822(&date).filter(DateTime::is_valid)?;
        u64::try_from(date.to_timestamp()).ok()
    }

    /// The times to judge a signature of the message by. The
    /// infrastructure's own field says best when the message arrived, then
    /// `arrived_at`, what the account's server says of it. Without either
    /// it counts as arriving `now`.
    pub(crate) fn times(&self, arrived_at: Option<i64>, now: u64) -> Times {
        Times {
            received: self
                .received_at()
                .or_else(|| u64::try_from(arrived_at?).ok())
                .unwrap_or(now),
            now,
        }
    }
}

/// What the validity of a signature is judged by.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Times {
    /// When the message arrived: a signature has to be valid then, not when
    /// the message is opened (RFC 6376 section 3.5).
    pub(crate) received: u64,
    /// Only what is later than this is in the future. An arrival time may be
    /// earlier than the signature: a mailbox moved to another server often
    /// has the messages' `Date` for it.
    pub(crate) now: u64,
}

/// The receiving block of `message`, whose receiving infrastructure consists
/// of the hosts `receiving` name.
pub(crate) fn block<'a>(
    message: &Message<'a>,
    receiving: &[String],
    confirm: &Confirm<'_>,
) -> Block<'a> {
    let infrastructure = Infrastructure::new(receiving);
    let mut block = Block::default();
    let mut reports = Vec::new();
    let mut return_path = None;
    let mut fields = message.headers.iter();
    while let Some(field) = fields.next() {
        if field.is("Authentication-Results") {
            reports.push(field.value);
        } else if field.is("Return-Path") {
            return_path.get_or_insert(field.value);
        }
        if !field.is("Received") {
            continue;
        }
        let by = received_by(field.value);
        let hop = hop(field.value, &by, &infrastructure, confirm);
        if matches!(hop, Hop::Foreign) {
            break;
        }
        // Only a field of the infrastructure proves that what is above it was
        // not written by the sender.
        block.reports.append(&mut reports);
        block.lowest = Some(field.value);
        match hop {
            Hop::Internal => continue,
            Hop::Foreign | Hop::Unknown => {}
            Hop::Border { ip, helo } => {
                block.border = Some(Border {
                    ip,
                    helo,
                    return_path: return_path.and_then(parse_return_path),
                });
                if google(&by) {
                    block.google_report = fields
                        .take_while(|field| !field.is("Received"))
                        .find(|field| field.is("Authentication-Results"))
                        .map(|field| field.value);
                }
            }
        }
        break;
    }
    block
}

/// What a `Received` field says about the step it records.
enum Hop {
    /// Between hosts of the infrastructure: the field below is theirs too.
    Internal,
    /// The infrastructure accepted the message from an outside client.
    Border { ip: IpAddr, helo: Option<String> },
    /// A host of the infrastructure wrote the field, but it does not tell
    /// where the message came from.
    Unknown,
    /// Written upstream.
    Foreign,
}

fn hop(value: &[u8], by: &By, infrastructure: &Infrastructure, confirm: &Confirm<'_>) -> Hop {
    let Some(items) = items(value).filter(|_| !matches!(by, By::Missing)) else {
        return Hop::Foreign;
    };
    let client = client(&items);
    let ip = client.as_ref().and_then(|client| client.ip);
    // The infrastructure's internal hosts often have names of another domain
    // (`compute1.internal`), so these hops are recognized whatever `by` says.
    if over_lmtp(&items) || ip.is_some_and(|ip| !routable(ip)) {
        return Hop::Internal;
    }
    if matches!(by, By::Host(host) if !infrastructure.owns(host)) {
        return Hop::Foreign;
    }
    let Some(client) = client else {
        let local = matches!(by, By::Internal)
            || items
                .iter()
                .any(|item| matches!(item, Item::Comment(text) if text.contains("from userid")));
        return if local { Hop::Internal } else { Hop::Unknown };
    };
    let Some(ip) = ip else {
        return Hop::Unknown;
    };
    if !google(by) {
        if exchange_online(by, ip) {
            return Hop::Internal;
        }
        let mut undecided = false;
        for name in client
            .names
            .iter()
            .filter(|name| infrastructure.owns(name) && dns_name(name))
        {
            match confirm(name, ip) {
                Some(true) => return Hop::Internal,
                Some(false) => {}
                None => undecided = true,
            }
        }
        if undecided {
            return Hop::Unknown;
        }
    }
    Hop::Border {
        ip,
        helo: client.helo,
    }
}

fn google(by: &By) -> bool {
    matches!(by, By::Host(host) if host.trim_end_matches('.').eq_ignore_ascii_case(GOOGLE_MX))
}

/// Whether `ip` is a server of Exchange Online that hands a message to
/// another one, `by`. Their names do not resolve, but their addresses are
/// `2603:10?6::/32`, in the block registered to Microsoft (`2603:1000::/24`)
/// and apart from the addresses of Azure's customers. Mail from the Internet
/// never comes from them.
fn exchange_online(by: &By, ip: IpAddr) -> bool {
    let By::Host(host) = by else { return false };
    let IpAddr::V6(ip) = ip else { return false };
    let [first, second, ..] = ip.segments();
    matches!(
        organizational_domain(host).as_str(),
        "outlook.com" | "office365.com"
    ) && first == 0x2603
        && second & 0xff0f == 0x1006
}

/// Whether the field records a delivery over LMTP (`with LMTP`, `LMTPS`,
/// `LMTPA`...).
fn over_lmtp(items: &[Item]) -> bool {
    let mut words = items
        .iter()
        .filter_map(|item| match item {
            Item::Word(word) => Some(word.as_str()),
            Item::Comment(_) => None,
        })
        .skip_while(|word| !word.eq_ignore_ascii_case("by"));
    words.any(|word| word.eq_ignore_ascii_case("with"))
        && words
            .next()
            .and_then(|protocol| protocol.get(..4))
            .is_some_and(|protocol| protocol.eq_ignore_ascii_case("LMTP"))
}

/// `<local@domain>` or `<>`; anything else (a route, a missing bracket, no
/// domain) is not an address SPF can check.
fn parse_return_path(value: &[u8]) -> Option<ReturnPath> {
    let text = std::str::from_utf8(value).ok()?;
    let text = text.split_whitespace().collect::<String>();
    let inner = text.strip_prefix('<')?.strip_suffix('>')?;
    if inner.is_empty() {
        return Some(ReturnPath::Null);
    }
    let (local, domain) = inner.rsplit_once('@')?;
    (!local.is_empty()
        && !domain.is_empty()
        && !inner.contains(['<', '>', ',', ':', '(', ')', '\\']))
    .then(|| ReturnPath::Address(inner.to_owned()))
}

/// One piece of a `Received` field outside the date: a word or a comment.
enum Item {
    Word(String),
    Comment(String),
}

/// The words and comments of the field before its `;`. Comments nest; their
/// text is returned flat.
fn items(value: &[u8]) -> Option<Vec<Item>> {
    let text = std::str::from_utf8(value).ok()?;
    let mut items = Vec::new();
    let mut word = String::new();
    let mut comment = String::new();
    let mut depth = 0_u32;
    let mut quoted = false;
    for ch in text.chars() {
        if depth > 0 {
            match ch {
                '(' => {
                    depth += 1;
                    comment.push(ch);
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        items.push(Item::Comment(std::mem::take(&mut comment)));
                    } else {
                        comment.push(ch);
                    }
                }
                '\r' | '\n' => comment.push(' '),
                _ => comment.push(ch),
            }
            continue;
        }
        match ch {
            '"' => {
                quoted = !quoted;
                word.push(ch);
            }
            '(' if !quoted => {
                if !word.is_empty() {
                    items.push(Item::Word(std::mem::take(&mut word)));
                }
                depth = 1;
            }
            ';' if !quoted => break,
            ch if ch.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    items.push(Item::Word(std::mem::take(&mut word)));
                }
            }
            ch => word.push(ch),
        }
    }
    if !word.is_empty() {
        items.push(Item::Word(word));
    }
    Some(items)
}

/// The client a `Received` field's `from` clause names.
struct Client {
    ip: Option<IpAddr>,
    /// The `HELO` name it gave.
    helo: Option<String>,
    /// Every name the clause has for it, claimed or looked up.
    names: Vec<String>,
}

/// The client of a `Received` field's `from` clause. Its address is the one
/// in the comment after the name, which the server that wrote the field
/// looked up itself (`from helo.example (rdns.example [192.0.2.5])`); an
/// address literal in place of the name stands for it when the comment has
/// none.
fn client(items: &[Item]) -> Option<Client> {
    let mut items = items.iter();
    items.find(|item| matches!(item, Item::Word(word) if word.eq_ignore_ascii_case("from")))?;
    let Some(Item::Word(name)) = items.next() else {
        return None;
    };
    let mut helo = Some(name.trim_end_matches('.').to_owned());
    let literal = address(name);
    if literal.is_some() {
        helo = None;
    }
    let mut names: Vec<String> = helo.clone().into_iter().collect();
    let mut seen = None;
    let mut explicit_helo = None;
    for item in items {
        match item {
            Item::Word(_) => break,
            Item::Comment(text) => {
                if seen.is_none() {
                    seen = comment_address(text);
                }
                for word in text
                    .split_whitespace()
                    .filter(|word| address(word).is_none())
                {
                    let name = word.trim_end_matches('.');
                    if !names.iter().any(|known| known == name) {
                        names.push(name.to_owned());
                    }
                }
                // qmail: `from unknown (HELO name) (192.0.2.5)`.
                if explicit_helo.is_none()
                    && let Some(rest) = text.trim().strip_prefix("HELO ")
                {
                    explicit_helo = Some(rest.trim().to_owned());
                }
            }
        }
    }
    if helo
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("unknown"))
    {
        helo = explicit_helo;
    }
    Some(Client {
        ip: seen.or(literal),
        helo: helo.filter(|name| !name.is_empty()),
        names,
    })
}

/// The address a comment names: bracketed, with an optional `IPv6:` tag or
/// port, else a bare address. The client chooses its `HELO` name and its
/// reverse name, and may choose an address for either: a comment that quotes
/// `HELO` names no address, and one in brackets goes before a bare one.
fn comment_address(text: &str) -> Option<IpAddr> {
    let mut words = text
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|word| !word.is_empty());
    let first = words.clone().next()?;
    if first.eq_ignore_ascii_case("HELO") || first.eq_ignore_ascii_case("EHLO") {
        return None;
    }
    words
        .clone()
        .filter(|word| word.starts_with('['))
        .find_map(address)
        .or_else(|| words.find_map(address))
}

/// An address as a `Received` field writes it: `192.0.2.5`, `[192.0.2.5]`,
/// `[192.0.2.5]:25`, `[IPv6:2001:db8::1]`.
fn address(word: &str) -> Option<IpAddr> {
    let word = word.trim_matches(['(', ')']);
    let inner = match word.strip_prefix('[') {
        Some(rest) => rest.split_once(']')?.0,
        None => word,
    };
    let inner = inner
        .get(..5)
        .filter(|tag| tag.eq_ignore_ascii_case("IPv6:"))
        .map_or(inner, |_| inner.get(5..).unwrap_or(""));
    if let Ok(ip) = inner.parse::<IpAddr>() {
        return Some(ip);
    }
    // `192.0.2.5:25`
    let (host, port) = inner.rsplit_once(':')?;
    port.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(())?;
    host.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

/// Whether `ip` can be a client on the Internet (documentation ranges are
/// accepted).
fn routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => routable_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => routable_v4(mapped),
            None => routable_v6(ip),
        },
    }
}

fn routable_v4(ip: Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast())
}

fn routable_v6(ip: Ipv6Addr) -> bool {
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local() || ip.is_unicast_link_local())
}

#[cfg(test)]
mod tests;
