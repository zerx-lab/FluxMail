//! The destinations a system reaches without its proxy, in the notations
//! environments and operating systems use.

use std::net::IpAddr;

use crate::bypass::Bypass;

/// An exception list: the entries as written, and the rules they make.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Exceptions {
    pub(crate) listed: Vec<String>,
    pub(crate) rules: Vec<Bypass>,
}

impl Exceptions {
    /// Reads `entries`; with `subdomains` a bare domain also covers what is
    /// under it. An entry that cannot be read is left out with a warning:
    /// its destinations go through the proxy.
    pub(super) fn read<'a>(entries: impl IntoIterator<Item = &'a str>, subdomains: bool) -> Self {
        let mut read = Self::default();
        for entry in entries {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            match rules(entry, subdomains) {
                Some(rules) => {
                    read.listed.push(entry.to_owned());
                    read.rules.extend(rules);
                }
                None => log::warn!("an entry of the system's proxy exceptions cannot be read"),
            }
        }
        read
    }
}

fn rules(entry: &str, subdomains: bool) -> Option<Vec<Bypass>> {
    if entry.eq_ignore_ascii_case("<local>") {
        return Some(vec![Bypass::Local]);
    }
    let entry = entry.split_once("://").map_or(entry, |(_, rest)| rest);
    let entry = without_port(entry);
    if let Some((address, prefix)) = entry.split_once('/') {
        return Some(vec![network(address, prefix)?]);
    }
    if entry != "*" && entry.contains('*') {
        if entry.contains(char::is_whitespace) {
            return None;
        }
        return Some(vec![match entry.strip_prefix('*') {
            Some(domain) if domain.starts_with('.') && !domain.contains('*') => {
                Bypass::parse(domain).ok()?
            }
            _ => Bypass::Pattern(entry.to_lowercase()),
        }]);
    }
    Some(match Bypass::parse(entry).ok()? {
        Bypass::Host(host) if subdomains && host.parse::<IpAddr>().is_err() => {
            vec![Bypass::Suffix(host.clone()), Bypass::Host(host)]
        }
        rule => vec![rule],
    })
}

/// `10.0.0.0/8`, or `169.254/16` as macOS writes it.
fn network(address: &str, prefix: &str) -> Option<Bypass> {
    let missing = if address.contains(':') {
        0
    } else {
        4_usize.saturating_sub(address.split('.').count())
    };
    let zeros = ".0".repeat(missing);
    Bypass::parse(&format!("{address}{zeros}/{prefix}")).ok()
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
    use super::*;

    fn skips(entry: &str, subdomains: bool, host: &str) -> bool {
        Exceptions::read([entry], subdomains)
            .rules
            .iter()
            .any(|rule| rule.matches(host))
    }

    #[test]
    fn each_notation_covers_what_it_names() {
        for (entry, inside, outside) in [
            ("*.local", "printer.local", "local"),
            ("*example.com", "badexample.com", "example.com.test"),
            ("192.168.*", "192.168.1.1", "192.169.1.1"),
            ("169.254/16", "169.254.7.7", "169.253.7.7"),
            ("10/8", "10.1.1.1", "11.1.1.1"),
            ("fe80::/10", "fe80::1", "fec0::1"),
            ("<local>", "intranet", "intranet.test"),
            ("http://web.test:8080", "web.test", "a.web.test"),
            ("::1", "[::1]", "::2"),
        ] {
            assert!(skips(entry, false, inside), "{entry} {inside}");
            assert!(!skips(entry, false, outside), "{entry} {outside}");
        }
        assert!(skips("*", false, "anything.test"));
        assert!(skips("web.test", true, "a.web.test"));
        assert!(!skips("10.0.0.1", true, "a.10.0.0.1"));
    }

    #[test]
    fn unreadable_entries_are_left_out_alone() {
        let read = Exceptions::read([" ", "a b", "x/9", "*.", "10.0.0.0/33", "ok.test"], false);
        assert_eq!(read.listed, ["ok.test"]);
        assert_eq!(read.rules, [Bypass::Host("ok.test".to_owned())]);
    }
}
