//! `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY`, in upper or
//! lower case.

use std::sync::Arc;

use super::ProxyTraffic;
use super::exceptions::Exceptions;
use super::url::parse_url;
use crate::proxy::Proxy;

/// Reads one environment variable.
pub(crate) type Environment = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The process's own environment.
pub(super) fn process() -> Environment {
    Arc::new(|name| std::env::var(name).ok())
}

/// What the environment names.
pub(super) struct Named {
    /// The one connections use first.
    pub(super) proxies: Vec<(ProxyTraffic, Proxy)>,
    /// The variable that decides but names no usable proxy, and why.
    pub(super) unusable: Option<(&'static str, &'static str)>,
    pub(super) exceptions: Exceptions,
}

/// `ALL_PROXY` comes first because mail is neither HTTP nor HTTPS; the
/// others serve as fallbacks.
const PROXY_VARIABLES: [(ProxyTraffic, [&str; 2]); 3] = [
    (ProxyTraffic::All, ["ALL_PROXY", "all_proxy"]),
    (ProxyTraffic::Https, ["HTTPS_PROXY", "https_proxy"]),
    (ProxyTraffic::Http, ["HTTP_PROXY", "http_proxy"]),
];

pub(super) fn read(environment: &Environment) -> Named {
    let first_of = |names: [&'static str; 2]| {
        names.into_iter().find_map(|name| {
            environment(name)
                .filter(|value| !value.trim().is_empty())
                .map(|value| (name, value))
        })
    };
    let mut proxies = Vec::new();
    let mut unusable = None;
    for (traffic, names) in PROXY_VARIABLES {
        let Some((name, value)) = first_of(names) else {
            continue;
        };
        match parse_url(&value) {
            Ok(proxy) => proxies.push((traffic, proxy)),
            Err(why) if proxies.is_empty() => {
                unusable = Some((name, why));
                break;
            }
            // An earlier variable decides.
            Err(_) => {}
        }
    }
    // Comma or space separated. A bare domain covers itself and its
    // subdomains, as curl reads it.
    let exceptions = first_of(["NO_PROXY", "no_proxy"])
        .map(|(_, list)| Exceptions::read(list.split([',', ' ', '\t']), true))
        .unwrap_or_default();
    Named {
        proxies,
        unusable,
        exceptions,
    }
}

/// An environment of `pairs` only.
#[cfg(test)]
pub(super) fn fixed(pairs: &[(&'static str, &'static str)]) -> Environment {
    let pairs = pairs.to_vec();
    Arc::new(move |name| {
        pairs
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bypass::Bypass;

    #[test]
    fn all_proxy_wins_and_the_others_are_listed_after_it() {
        let named = read(&fixed(&[
            ("https_proxy", "http://web.example:3128"),
            ("HTTP_PROXY", "nonsense"),
            ("ALL_PROXY", "socks5h://[::1]:9050"),
        ]));
        let hosts: Vec<_> = named
            .proxies
            .iter()
            .map(|(traffic, proxy)| (*traffic, proxy.host.as_str(), proxy.port))
            .collect();
        assert_eq!(
            hosts,
            [
                (ProxyTraffic::All, "::1", 9050),
                (ProxyTraffic::Https, "web.example", 3128),
            ]
        );
        assert_eq!(named.unusable, None);
    }

    #[test]
    fn an_empty_variable_is_not_set() {
        let named = read(&fixed(&[("ALL_PROXY", "  "), ("NO_PROXY", "")]));
        assert!(named.proxies.is_empty() && named.unusable.is_none());
        assert_eq!(named.exceptions, Exceptions::default());
    }

    #[test]
    fn the_deciding_variable_must_name_a_proxy() {
        let named = read(&fixed(&[
            ("HTTPS_PROXY", "ftp://web.example"),
            ("HTTP_PROXY", "http://web.example"),
        ]));
        assert_eq!(named.unusable.unwrap().0, "HTTPS_PROXY");
        assert!(named.proxies.is_empty());
    }

    #[test]
    fn no_proxy_takes_domains_networks_wildcards_and_ports() {
        let skips = |list: &'static str, host: &str| {
            let rules = read(&fixed(&[("no_proxy", list)])).exceptions.rules;
            rules.iter().any(|rule| rule.matches(host))
        };
        let list =
            ".corp.example,intranet.example:993 10.0.0.0/8 [::1]:25,*.lab.example, 172.16.* bad/9";
        for host in [
            "mail.corp.example",
            "intranet.example",
            "a.intranet.example",
            "10.9.9.9",
            "::1",
            "x.lab.example",
            "172.16.3.4",
        ] {
            assert!(skips(list, host), "{host}");
        }
        for host in ["example", "notintranet.example", "corp.example", "11.0.0.1"] {
            assert!(!skips(list, host), "{host}");
        }
        assert!(skips("a.test,*", "public.example"));
        assert_eq!(
            read(&fixed(&[("NO_PROXY", "*")])).exceptions.rules,
            [Bypass::All]
        );
    }
}
