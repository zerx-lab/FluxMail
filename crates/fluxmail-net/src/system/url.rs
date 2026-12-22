//! Proxy addresses as people and systems write them. The errors never
//! repeat the text, which may hold a login.

use std::net::Ipv6Addr;

use crate::proxy::{Proxy, ProxyCredentials, ProxyKind};

/// `scheme://[user[:password]@]host[:port][/]`.
pub(super) fn parse_url(text: &str) -> Result<Proxy, &'static str> {
    let (scheme, rest) = text
        .trim()
        .split_once("://")
        .ok_or("it is not a proxy URL (scheme://host:port)")?;
    let (kind, default_port) = scheme_kind(scheme)?;
    parse_authority(kind, rest, default_port)
}

/// `[scheme://][user[:password]@]host[:port]`: without a scheme the proxy
/// speaks `kind`, without a port it is on `port`.
#[cfg(any(test, target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(super) fn parse_address(text: &str, kind: ProxyKind, port: u16) -> Result<Proxy, &'static str> {
    let text = text.trim();
    match text.split_once("://") {
        Some((scheme, rest)) => parse_authority(scheme_kind(scheme)?.0, rest, port),
        None => parse_authority(kind, text, port),
    }
}

fn scheme_kind(scheme: &str) -> Result<(ProxyKind, u16), &'static str> {
    match scheme.to_ascii_lowercase().as_str() {
        "socks4" | "socks4a" => Ok((ProxyKind::Socks4, 1080)),
        "socks5" | "socks5h" | "socks" => Ok((ProxyKind::Socks5, 1080)),
        "http" => Ok((ProxyKind::HttpConnect, 80)),
        "https" => Ok((ProxyKind::Https, 443)),
        _ => Err("its proxy scheme is not supported"),
    }
}

fn parse_authority(kind: ProxyKind, rest: &str, default_port: u16) -> Result<Proxy, &'static str> {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (login, address) = match authority.rsplit_once('@') {
        Some((login, address)) => (Some(login), address),
        None => (None, authority),
    };
    let (host, port) = split_host_port(address, default_port)?;
    let credentials = login
        .map(|login| {
            let (user, password) = login.split_once(':').unwrap_or((login, ""));
            Ok::<_, &'static str>(ProxyCredentials {
                username: percent_decode(user)?,
                password: percent_decode(password)?,
            })
        })
        .transpose()?;
    Ok(Proxy {
        kind,
        host: host.to_owned(),
        port,
        credentials,
    })
}

fn split_host_port(text: &str, default_port: u16) -> Result<(&str, u16), &'static str> {
    const BAD: &str = "it has no usable host and port";
    let port_of = |port: &str| port.parse().ok().filter(|port| *port != 0).ok_or(BAD);
    if text.parse::<Ipv6Addr>().is_ok() {
        return Ok((text, default_port));
    }
    if let Some(inner) = text.strip_prefix('[') {
        let (host, rest) = inner.split_once(']').ok_or(BAD)?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port_of(port)?,
            None if rest.is_empty() => default_port,
            None => return Err(BAD),
        };
        return Ok((host, port));
    }
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, port_of(port)?),
        None => (text, default_port),
    };
    if host.is_empty() || host.contains(|c: char| c == ':' || c.is_whitespace()) {
        return Err(BAD);
    }
    Ok((host, port))
}

fn percent_decode(text: &str) -> Result<String, &'static str> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut input = text.bytes();
    while let Some(byte) = input.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let digit = |byte: Option<u8>| {
            byte.and_then(|byte| char::from(byte).to_digit(16))
                .and_then(|digit| u8::try_from(digit).ok())
        };
        let (Some(high), Some(low)) = (digit(input.next()), digit(input.next())) else {
            return Err("its login has a bad %-escape");
        };
        bytes.push(high << 4 | low);
    }
    String::from_utf8(bytes).map_err(|_| "its login is not UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes_pick_the_protocol_and_the_default_port() {
        for (text, kind, host, port) in [
            ("socks4a://10.0.0.1", ProxyKind::Socks4, "10.0.0.1", 1080),
            ("socks5h://[::1]:9050", ProxyKind::Socks5, "::1", 9050),
            (
                "http://gw.example/",
                ProxyKind::HttpConnect,
                "gw.example",
                80,
            ),
            ("HTTPS://gw.example", ProxyKind::Https, "gw.example", 443),
        ] {
            let proxy = parse_url(text).unwrap();
            assert_eq!(
                (proxy.kind, proxy.host.as_str(), proxy.port),
                (kind, host, port)
            );
        }
    }

    #[test]
    fn an_address_takes_what_it_does_not_say_from_the_caller() {
        let bare = parse_address("::1", ProxyKind::Socks5, 7890).unwrap();
        assert_eq!((bare.host.as_str(), bare.port), ("::1", 7890));
        let full = parse_address("http://ada:p%40ss@gw.example:81", ProxyKind::Socks4, 7890);
        assert_eq!(
            full.unwrap(),
            Proxy {
                kind: ProxyKind::HttpConnect,
                host: "gw.example".to_owned(),
                port: 81,
                credentials: Some(ProxyCredentials {
                    username: "ada".to_owned(),
                    password: "p@ss".to_owned(),
                }),
            }
        );
    }

    #[test]
    fn unusable_addresses_are_refused() {
        for bad in [
            "proxy.example:1080",
            "ftp://proxy.example",
            "http://",
            "http://host:port",
            "http://host:0",
            "http://u:%zz@host",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }
}
