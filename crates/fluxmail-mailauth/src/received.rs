//! Where a message came from, read from the receiving block of its header:
//! the connection the account's border server accepted it on, and the
//! envelope sender its final delivery recorded.
//!
//! The rule (the same trust rule [`crate::results`] applies to
//! `Authentication-Results`): servers prepend what they write, so the block
//! of fields the account's own infrastructure wrote runs from the top down
//! to the first `Received` field whose `by` host is not part of it.
//!
//! - The border `Received` field is the lowest one in that block whose `by`
//!   is a host of the infrastructure (by organizational domain). It was
//!   written when the message first reached the infrastructure, so its
//!   `from` clause names the outside client: the `HELO` name it said and the
//!   address the server saw.
//! - The `Return-Path` field is the topmost one above the border field. A
//!   delivery agent prepends it when it hands the message to the mailbox;
//!   one below the border field was written by the sender.
//!
//! A border client in a private, loopback or link-local range is an internal
//! hop the infrastructure did not label as such, so no SPF check can be made
//! from it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::canon::Message;
use crate::results::{By, Infrastructure, received_by};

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

/// The border connection of `message`, whose receiving infrastructure
/// consists of the hosts `receiving` name.
pub(crate) fn border(message: &Message<'_>, receiving: &[String]) -> Option<Border> {
    let infrastructure = Infrastructure::new(receiving);
    let mut lowest = None;
    let mut return_path = None;
    for (index, field) in message.headers.iter().enumerate() {
        if field.is("Received") {
            match received_by(field.value) {
                By::Host(host) if infrastructure.owns(&host) => lowest = Some((index, field.value)),
                By::Internal => {}
                By::Host(_) | By::Missing => break,
            }
        } else if field.is("Return-Path") && return_path.is_none() {
            return_path = Some((index, field.value));
        }
    }
    let (border_index, received) = lowest?;
    let (ip, helo) = client(received)?;
    if !routable(ip) {
        return None;
    }
    let return_path = return_path
        .filter(|(index, _)| *index < border_index)
        .and_then(|(_, value)| parse_return_path(value));
    Some(Border {
        ip,
        helo,
        return_path,
    })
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

/// The client of a `Received` field's `from` clause: its address and the
/// `HELO` name it gave. The address is the one in the comment after the
/// name, which the server that wrote the field looked up itself
/// (`from helo.example (rdns.example [192.0.2.5])`); an address literal in
/// place of the name stands for it when the comment has none.
fn client(value: &[u8]) -> Option<(IpAddr, Option<String>)> {
    let items = items(value)?;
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
    let mut seen = None;
    let mut explicit_helo = None;
    for item in items {
        match item {
            Item::Word(_) => break,
            Item::Comment(text) => {
                if seen.is_none() {
                    seen = comment_address(text);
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
    let helo = helo.filter(|name| !name.is_empty());
    Some((seen.or(literal)?, helo))
}

/// The address a comment names: bracketed, with an optional `IPv6:` tag or
/// port, else a bare address.
fn comment_address(text: &str) -> Option<IpAddr> {
    text.split(|ch: char| ch.is_whitespace() || ch == ',')
        .find_map(address)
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
