//! Destinations that skip the proxy: one host, the subdomains of a domain,
//! a network of addresses, or everything.

use std::net::IpAddr;

/// Why a bypass rule cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BypassError(String);

/// One bypass rule.
///
/// Matching never resolves a name: a proxy exists so that the name stays
/// off the local network. A [`Cidr`](Self::Cidr) rule therefore only
/// matches a destination written as an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bypass {
    /// Every destination.
    All,
    /// One host, written as a name or as an address. Names compare without
    /// case and without a trailing dot.
    Host(String),
    /// Every subdomain of a domain, written `.example.com` (the domain
    /// itself is a [`Host`](Self::Host) rule). Holds the domain without the
    /// leading dot, lowercase.
    Suffix(String),
    /// Every address of a network, written `10.0.0.0/8` or `fe80::/10`.
    Cidr {
        /// The network address, host bits cleared.
        network: IpAddr,
        /// How many leading bits the network fixes.
        prefix: u8,
    },
}

impl Bypass {
    /// Reads `*`, `.example.com`, `10.0.0.0/8`, a host name or an address.
    pub fn parse(text: &str) -> Result<Self, BypassError> {
        let text = text.trim();
        let invalid = |why: &str| BypassError(format!("{text:?} is not a bypass rule: {why}"));
        if text.is_empty() {
            return Err(BypassError("a bypass rule is empty".to_owned()));
        }
        if text == "*" {
            return Ok(Self::All);
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid("it contains spaces or control characters"));
        }
        if let Some((address, prefix)) = text.split_once('/') {
            let address = host_text(address)
                .parse::<IpAddr>()
                .map_err(|_| invalid("the part before / is not an IP address"))?;
            let prefix = prefix
                .parse::<u8>()
                .ok()
                .filter(|prefix| *prefix <= max_prefix(address))
                .ok_or_else(|| invalid("the prefix length is out of range"))?;
            return Ok(Self::Cidr {
                network: mask(address, prefix),
                prefix,
            });
        }
        if let Some(domain) = text.strip_prefix('.') {
            let domain = domain.trim_end_matches('.').to_lowercase();
            if domain.is_empty() || domain.starts_with('.') {
                return Err(invalid("no domain after the dot"));
            }
            return Ok(Self::Suffix(domain));
        }
        let host = host_text(text);
        match host.parse::<IpAddr>() {
            Ok(address) => Ok(Self::Host(address.to_string())),
            Err(_) => {
                let host = host.trim_end_matches('.').to_lowercase();
                if host.is_empty() {
                    return Err(invalid("no host"));
                }
                Ok(Self::Host(host))
            }
        }
    }

    /// Whether a connection to `host` (a name, or an address, bracketed or
    /// not) skips the proxy.
    pub fn matches(&self, host: &str) -> bool {
        let host = host_text(host);
        let address = host.parse::<IpAddr>().ok();
        match self {
            Self::All => true,
            Self::Host(rule) => match address {
                Some(address) => address.to_string() == *rule,
                None => host.trim_end_matches('.').eq_ignore_ascii_case(rule),
            },
            Self::Suffix(domain) => {
                address.is_none() && {
                    let host = host.trim_end_matches('.').to_lowercase();
                    host.strip_suffix(domain.as_str())
                        .is_some_and(|rest| rest.ends_with('.'))
                }
            }
            Self::Cidr { network, prefix } => address.is_some_and(|address| {
                address.is_ipv4() == network.is_ipv4() && mask(address, *prefix) == *network
            }),
        }
    }
}

/// The host without the brackets of an IPv6 literal.
fn host_text(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
}

fn max_prefix(address: IpAddr) -> u8 {
    if address.is_ipv4() { 32 } else { 128 }
}

/// `address` with every bit after the first `prefix` cleared.
fn mask(address: IpAddr, prefix: u8) -> IpAddr {
    match address {
        IpAddr::V4(address) => {
            let keep = u32::from(prefix.min(32));
            let mask = u32::MAX.checked_shl(32 - keep).unwrap_or(0);
            IpAddr::V4((u32::from(address) & mask).into())
        }
        IpAddr::V6(address) => {
            let keep = u32::from(prefix.min(128));
            let mask = u128::MAX.checked_shl(128 - keep).unwrap_or(0);
            IpAddr::V6((u128::from(address) & mask).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(text: &str) -> Bypass {
        Bypass::parse(text).unwrap()
    }

    #[test]
    fn an_exact_host_ignores_case_and_the_trailing_dot_but_not_subdomains() {
        let rule = rule("Mail.Example.COM.");
        assert!(rule.matches("mail.example.com"));
        assert!(rule.matches("MAIL.example.com."));
        assert!(!rule.matches("imap.mail.example.com"));
        assert!(!rule.matches("example.com"));
    }

    #[test]
    fn a_suffix_covers_the_subdomains_only() {
        let rule = rule(".Example.com");
        assert!(rule.matches("mail.example.com"));
        assert!(rule.matches("a.b.example.com"));
        assert!(!rule.matches("example.com"));
        assert!(!rule.matches("badexample.com"));
        assert!(!rule.matches("example.com.evil.test"));
    }

    #[test]
    fn a_network_covers_addresses_of_its_family_only() {
        let rule = rule("10.1.2.3/8");
        assert_eq!(
            rule,
            Bypass::Cidr {
                network: "10.0.0.0".parse().unwrap(),
                prefix: 8
            }
        );
        assert!(rule.matches("10.255.0.1"));
        assert!(!rule.matches("11.0.0.1"));
        assert!(!rule.matches("::a00:1"));
        // A name is never resolved to be checked.
        assert!(!rule.matches("intranet.example"));

        let v6 = self::rule("fe80::/10");
        assert!(v6.matches("fe80::1"));
        assert!(v6.matches("[febf::1]"));
        assert!(!v6.matches("fec0::1"));
        assert!(!v6.matches("10.0.0.1"));
        assert!(self::rule("0.0.0.0/0").matches("192.0.2.1"));
        assert!(self::rule("192.0.2.7/32").matches("192.0.2.7"));
        assert!(!self::rule("192.0.2.7/32").matches("192.0.2.8"));
    }

    #[test]
    fn an_address_host_compares_as_an_address() {
        assert!(rule("[::1]").matches("::1"));
        assert!(rule("0:0:0:0:0:0:0:1").matches("[::1]"));
        assert!(rule("127.0.0.1").matches("127.0.0.1"));
        assert!(!rule("127.0.0.1").matches("127.0.0.2"));
    }

    #[test]
    fn star_matches_everything() {
        assert!(rule("*").matches("anything.test"));
        assert!(rule(" * ").matches("10.0.0.1"));
    }

    #[test]
    fn malformed_rules_are_refused() {
        for bad in [
            "",
            "  ",
            "a b",
            "10.0.0.0/33",
            "::/129",
            "example.com/8",
            "10.0.0.0/",
            "10.0.0.0/x",
            ".",
            "..example.com",
        ] {
            assert!(Bypass::parse(bad).is_err(), "{bad:?}");
        }
    }
}
