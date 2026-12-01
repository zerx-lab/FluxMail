//! Syntax checks for everything read from the network. A document, a DNS
//! answer or a redirect decides where a password goes, so a host that a
//! connect call could misread, or that points inside the user's own
//! machine or network, is refused here instead of being passed on.

use std::net::Ipv4Addr;

/// The longest DNS name (RFC 1035).
const HOST_MAX: usize = 253;

/// The longest DNS label (RFC 1035).
const LABEL_MAX: usize = 63;

/// The longest URL taken from a redirect or an answer.
const URL_MAX: usize = 2048;

/// A fully qualified DNS name or a public IPv4 address: nothing a connect
/// call could misread as a port, path or option, no bare name that only
/// resolves on one network, and no loopback or private address.
pub(crate) fn is_host(host: &str) -> bool {
    if host.len() > HOST_MAX || !host.contains('.') {
        return false;
    }
    let labels_ok = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= LABEL_MAX
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    if !labels_ok {
        return false;
    }
    // A numeric last label is an address, not a name: parsers read
    // `1.2.3.4`, `1.2.3` and `1.2.0x3` as addresses.
    let numeric = host
        .rsplit('.')
        .next()
        .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()));
    if numeric {
        return host.parse::<Ipv4Addr>().is_ok_and(is_public);
    }
    !host.eq_ignore_ascii_case("localhost") && !host.to_ascii_lowercase().ends_with(".localhost")
}

fn is_public(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    let shared = first == 100 && (64..128).contains(&second);
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || shared
        || first == 0)
}

/// A usable TCP port.
pub(crate) fn is_port(port: u16) -> bool {
    port != 0
}

/// The host of `url` when it is a plain `https://host[:port]/…` URL: no
/// user info, a valid host and port, ASCII without whitespace or controls.
pub(crate) fn https_host(url: &str) -> Option<&str> {
    if url.len() > URL_MAX || !url.bytes().all(|byte| byte.is_ascii_graphic()) {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest.get(..end)?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if let Some(port) = port
        && !port.parse::<u16>().is_ok_and(is_port)
    {
        return None;
    }
    is_host(host).then_some(host)
}

/// The registrable domain of `host` (`mx.mail.example.co.uk` gives
/// `example.co.uk`), by the public suffix list.
pub(crate) fn registrable(host: &str) -> Option<&str> {
    psl::domain_str(host)
}

/// Whether both names sit under the same registrable domain.
pub(crate) fn same_site(first: &str, second: &str) -> bool {
    match (registrable(first), registrable(second)) {
        (Some(first), Some(second)) => first.eq_ignore_ascii_case(second),
        _ => false,
    }
}

/// Whether `host` is `domain` or a name below it.
pub(crate) fn within(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_must_be_plain_qualified_names() {
        for good in [
            "imap.example.com",
            "a-b.example.co.uk",
            "mx_1.example.org",
            "8.8.8.8",
        ] {
            assert!(is_host(good), "{good}");
        }
        for bad in [
            "",
            "localhost",
            "imap",
            "foo.localhost",
            "imap.example.com:993",
            "imap.example.com/x",
            "user@imap.example.com",
            "imap.example.com.",
            ".example.com",
            "a..example.com",
            "-a.example.com",
            "a-.example.com",
            "exa mple.com",
            "[::1]",
            "1.2.3",
            "example.123",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
        ] {
            assert!(!is_host(bad), "{bad}");
        }
        assert!(!is_host(&format!("{}.com", "a".repeat(64))));
        assert!(!is_host(&format!("{}.com", "a.".repeat(130))));
    }

    #[test]
    fn urls_must_be_plain_https() {
        assert_eq!(
            https_host("https://api.example.com/jmap/session"),
            Some("api.example.com")
        );
        assert_eq!(
            https_host("https://api.example.com:8443/x?y=1"),
            Some("api.example.com")
        );
        for bad in [
            "http://api.example.com/",
            "https://user:pw@api.example.com/",
            "https://api.example.com:0/",
            "https://api.example.com:99999/",
            "https://localhost/",
            "https://127.0.0.1/",
            "https:///x",
            "https://api.example.com/ x",
            "ftp://api.example.com/",
        ] {
            assert_eq!(https_host(bad), None, "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(URL_MAX));
        assert_eq!(https_host(&long), None);
    }

    #[test]
    fn sites_follow_the_public_suffix_list() {
        assert_eq!(registrable("mx.mail.example.co.uk"), Some("example.co.uk"));
        assert_eq!(
            registrable("mail.protection.outlook.com"),
            Some("outlook.com")
        );
        assert_eq!(registrable("com"), None);
        assert!(same_site("imap.example.org", "example.org"));
        assert!(!same_site("imap.example.co.uk", "other.co.uk"));
        assert!(!same_site("co.uk", "co.uk"));
    }

    #[test]
    fn within_stops_at_label_boundaries() {
        assert!(within("imap.gmail.com", "gmail.com"));
        assert!(within("gmail.com", "gmail.com"));
        assert!(!within("evilgmail.com", "gmail.com"));
    }
}
