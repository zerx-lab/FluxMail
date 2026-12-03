//! The proxy the environment names: `ALL_PROXY`, `HTTPS_PROXY` and
//! `HTTP_PROXY` (upper or lower case) and the `NO_PROXY` exceptions.
//!
//! Only the environment is read. The operating system's own proxy settings
//! (System Settings on macOS, the registry on Windows, PAC scripts) need
//! platform bindings with native dependencies, which the mail client does
//! not carry.

use std::sync::Arc;

use crate::bypass::Bypass;
use crate::proxy::{Proxy, ProxyCredentials, ProxyKind};

/// Reads one environment variable.
pub(crate) type Environment = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The process's own environment.
pub(crate) fn process() -> Environment {
    Arc::new(|name| std::env::var(name).ok())
}

/// What the environment says: the proxy, if any, and where it is not used.
#[derive(Debug, Default)]
pub(crate) struct Settings {
    pub(crate) proxy: Option<Proxy>,
    pub(crate) no_proxy: Vec<Bypass>,
}

/// Variables that name the proxy, first match wins. `ALL_PROXY` comes first
/// because mail is neither HTTP nor HTTPS; the others serve as fallbacks.
const PROXY_VARIABLES: [&str; 6] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// Reads the proxy and the exceptions. A variable that names a proxy
/// nobody can use is an error: carrying on without it would send traffic
/// the person meant to route elsewhere straight out.
pub(crate) fn read(environment: &Environment) -> Result<Settings, String> {
    let named = PROXY_VARIABLES.iter().find_map(|name| {
        environment(name)
            .filter(|value| !value.trim().is_empty())
            .map(|value| (*name, value))
    });
    let proxy = named
        .map(|(name, value)| parse_url(&value).map_err(|why| format!("{name}: {why}")))
        .transpose()?;
    let no_proxy = ["NO_PROXY", "no_proxy"]
        .iter()
        .find_map(|name| environment(name).filter(|value| !value.trim().is_empty()))
        .map(|list| exceptions(&list))
        .unwrap_or_default();
    Ok(Settings { proxy, no_proxy })
}

/// `scheme://[user[:password]@]host[:port][/]`.
pub(crate) fn parse_url(text: &str) -> Result<Proxy, String> {
    let text = text.trim();
    let (scheme, rest) = text
        .split_once("://")
        .ok_or_else(|| format!("{text:?} is not a proxy URL (scheme://host:port)"))?;
    let (kind, default_port) = match scheme.to_ascii_lowercase().as_str() {
        "socks4" | "socks4a" => (ProxyKind::Socks4, 1080),
        "socks5" | "socks5h" | "socks" => (ProxyKind::Socks5, 1080),
        "http" => (ProxyKind::HttpConnect, 80),
        "https" => (ProxyKind::Https, 443),
        other => return Err(format!("the proxy scheme {other:?} is not supported")),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let (login, hostport) = match authority.rsplit_once('@') {
        Some((login, hostport)) => (Some(login), hostport),
        None => (None, authority),
    };
    let (host, port) = split_host_port(hostport, default_port)?;
    let credentials = login
        .map(|login| {
            let (user, password) = login.split_once(':').unwrap_or((login, ""));
            Ok::<_, String>(ProxyCredentials {
                username: percent_decode(user)?,
                password: percent_decode(password)?,
            })
        })
        .transpose()?;
    Ok(Proxy {
        kind,
        host,
        port,
        credentials,
    })
}

fn split_host_port(text: &str, default_port: u16) -> Result<(String, u16), String> {
    let bad = || format!("{text:?} is not a proxy host and port");
    if let Some(inner) = text.strip_prefix('[') {
        let (host, rest) = inner.split_once(']').ok_or_else(bad)?;
        let port = match rest.strip_prefix(':') {
            Some(port) => port.parse().map_err(|_| bad())?,
            None if rest.is_empty() => default_port,
            None => return Err(bad()),
        };
        return Ok((host.to_owned(), port));
    }
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| bad())?),
        None => (text, default_port),
    };
    if host.is_empty() || host.contains(':') {
        return Err(bad());
    }
    Ok((host.to_owned(), port))
}

fn percent_decode(text: &str) -> Result<String, String> {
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
            return Err("the proxy login has a bad %-escape".to_owned());
        };
        bytes.push(high << 4 | low);
    }
    String::from_utf8(bytes).map_err(|_| "the proxy login is not UTF-8".to_owned())
}

/// The rules of a `NO_PROXY` list: comma or space separated. A bare domain
/// covers itself and its subdomains, as curl reads it. An entry that cannot
/// be read is skipped with a warning; it only ever narrows what bypasses.
fn exceptions(list: &str) -> Vec<Bypass> {
    let mut rules = Vec::new();
    for entry in list
        .split([',', ' ', '\t'])
        .filter(|entry| !entry.is_empty())
    {
        let entry = without_port(entry);
        match Bypass::parse(entry) {
            Ok(Bypass::Host(host)) if host.parse::<std::net::IpAddr>().is_err() => {
                rules.push(Bypass::Suffix(host.clone()));
                rules.push(Bypass::Host(host));
            }
            Ok(rule) => rules.push(rule),
            Err(error) => log::warn!("NO_PROXY entry ignored: {error}"),
        }
    }
    rules
}

/// `host:8080` and `[::1]:25` without the port; an IPv6 address without
/// brackets, whose colons are not a port, is kept whole.
fn without_port(entry: &str) -> &str {
    if let Some((host, port)) = entry.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
    {
        return host;
    }
    if let Some((host, port)) = entry.rsplit_once("]:")
        && port.bytes().all(|byte| byte.is_ascii_digit())
    {
        return host.strip_prefix('[').unwrap_or(host);
    }
    entry
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn environment(pairs: &[(&str, &str)]) -> Environment {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        Arc::new(move |name| map.get(name).cloned())
    }

    #[test]
    fn all_proxy_wins_and_schemes_pick_the_protocol() {
        let settings = read(&environment(&[
            ("HTTPS_PROXY", "http://web.example:3128"),
            ("ALL_PROXY", "socks5h://ada:p%40ss@[::1]:9050"),
        ]))
        .unwrap();
        assert_eq!(
            settings.proxy,
            Some(Proxy {
                kind: ProxyKind::Socks5,
                host: "::1".to_owned(),
                port: 9050,
                credentials: Some(ProxyCredentials {
                    username: "ada".to_owned(),
                    password: "p@ss".to_owned(),
                }),
            })
        );
        let fallback = read(&environment(&[("http_proxy", "https://gw.example/")]))
            .unwrap()
            .proxy
            .unwrap();
        assert_eq!(
            (fallback.kind, fallback.host.as_str(), fallback.port),
            (ProxyKind::Https, "gw.example", 443)
        );
        assert_eq!(
            parse_url("socks4a://10.0.0.1").unwrap().kind,
            ProxyKind::Socks4
        );
        assert_eq!(parse_url("socks4://10.0.0.1").unwrap().port, 1080);
    }

    #[test]
    fn nothing_set_means_no_proxy() {
        let settings = read(&environment(&[("ALL_PROXY", "  ")])).unwrap();
        assert_eq!(settings.proxy, None);
        assert!(settings.no_proxy.is_empty());
    }

    #[test]
    fn an_unusable_proxy_variable_is_an_error_not_a_direct_connection() {
        for bad in [
            "proxy.example:1080",
            "ftp://proxy.example",
            "http://",
            "http://host:port",
            "http://u:%zz@host",
        ] {
            let error = read(&environment(&[("ALL_PROXY", bad)])).unwrap_err();
            assert!(error.starts_with("ALL_PROXY: "), "{bad}: {error}");
        }
    }

    #[test]
    fn no_proxy_lists_become_bypass_rules() {
        let settings = read(&environment(&[
            ("ALL_PROXY", "socks5://p.example"),
            (
                "no_proxy",
                "localhost, .corp.example,intranet.example:993 10.0.0.0/8 [::1]:25 * bad rule/9",
            ),
        ]))
        .unwrap();
        let rules = settings.no_proxy;
        let skips = |host: &str| rules.iter().any(|rule| rule.matches(host));
        assert!(skips("localhost"));
        assert!(skips("sub.localhost"));
        assert!(skips("mail.corp.example"));
        assert!(skips("intranet.example"));
        assert!(skips("a.intranet.example"));
        assert!(skips("10.9.9.9"));
        assert!(skips("::1"));
        // `*` is in the list: everything skips.
        assert!(skips("public.example"));
        assert!(rules.contains(&Bypass::All));
    }

    #[test]
    fn without_the_star_other_hosts_still_use_the_proxy() {
        let rules = read(&environment(&[("NO_PROXY", "example.org,192.168.0.0/16")]))
            .unwrap()
            .no_proxy;
        let skips = |host: &str| rules.iter().any(|rule| rule.matches(host));
        assert!(skips("mail.example.org"));
        assert!(skips("192.168.4.4"));
        assert!(!skips("example.com"));
        assert!(!skips("notexample.org"));
    }
}
