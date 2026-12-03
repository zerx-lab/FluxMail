//! The URL of a `REFERRAL` (RFC 5804 section 1.3): `sieve://[userinfo@]host[:port]`
//! (RFC 5804 section 3), the server that holds the account's scripts.

use fluxmail_engine::RemoteError;
use fluxmail_proto::{Endpoint, Security};

use crate::error::protocol;

/// ManageSieve's port (RFC 5804 section 1.8): the one a URL without a port
/// names.
const DEFAULT_PORT: u16 = 4190;

/// Where a referral sends the client.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Referral {
    host: String,
    port: u16,
    /// The login name the URL carries. Its password part, if any, is
    /// dropped: a password is never taken from a URL a server sent.
    pub(crate) username: Option<String>,
}

impl Referral {
    pub(crate) fn parse(url: &str) -> Result<Self, RemoteError> {
        let bad = || {
            protocol(format!(
                "the server referred the client to {url:?}, which is not a sieve:// URL"
            ))
        };
        let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
        if !scheme.eq_ignore_ascii_case("sieve") {
            return Err(bad());
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, authority),
        };
        let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
            let (host, after) = bracketed.split_once(']').ok_or_else(bad)?;
            let port = match after.strip_prefix(':') {
                Some(port) => Some(port),
                None if after.is_empty() => None,
                None => return Err(bad()),
            };
            (host, port)
        } else {
            match hostport.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (hostport, None),
            }
        };
        if host.is_empty() {
            return Err(bad());
        }
        let port = match port {
            Some(port) => port
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(bad)?,
            None => DEFAULT_PORT,
        };
        let username = match userinfo.map(|userinfo| userinfo.split(':').next().unwrap_or_default())
        {
            None | Some("") => None,
            Some(name) => Some(percent_decode(name).ok_or_else(bad)?),
        };
        Ok(Self {
            host: host.to_owned(),
            port,
            username,
        })
    }

    /// The server to connect to. It is reached over TLS whatever the server
    /// that referred the client to it was: by `STARTTLS`, except where the
    /// URL names the port of a server that was reached with TLS from the
    /// first byte.
    pub(crate) fn endpoint(&self, referrer: &Endpoint) -> Endpoint {
        let security = if self.port == referrer.port && referrer.security == Security::Tls {
            Security::Tls
        } else {
            Security::StartTls
        };
        Endpoint {
            host: self.host.clone(),
            port: self.port,
            security,
        }
    }
}

/// `text` with its `%XX` escapes decoded; `None` for a bad escape or text
/// that is not UTF-8 afterwards.
fn percent_decode(text: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn referral(url: &str) -> Referral {
        Referral::parse(url).unwrap()
    }

    #[test]
    fn a_url_without_a_port_names_the_managesieve_port() {
        let found = referral("sieve://sieve.example.com");
        assert_eq!(found.host, "sieve.example.com");
        assert_eq!(found.port, 4190);
        assert_eq!(found.username, None);
    }

    #[test]
    fn userinfo_port_path_and_brackets_are_read() {
        let found = referral("SIEVE://ada%40example.com:secret@[2001:db8::1]:2000/script");
        assert_eq!(found.host, "2001:db8::1");
        assert_eq!(found.port, 2000);
        assert_eq!(found.username.as_deref(), Some("ada@example.com"));
    }

    #[test]
    fn urls_that_are_not_sieve_urls_are_refused() {
        for url in [
            "imap://host",
            "host",
            "sieve://",
            "sieve://host:0",
            "sieve://host:99999",
            "sieve://[::1",
            "sieve://[::1]x",
            "sieve://%zz@host",
        ] {
            let error = Referral::parse(url).unwrap_err();
            assert!(error.message.contains(url), "{url}: {error}");
        }
    }

    #[test]
    fn a_referred_server_is_reached_over_tls_only() {
        let referrer = |port, security| Endpoint {
            host: "a.example.com".to_owned(),
            port,
            security,
        };
        let other = referral("sieve://b.example.com");
        for security in [Security::Plain, Security::StartTls, Security::Tls] {
            let found = other.endpoint(&referrer(4190, security));
            assert_eq!(
                found.security,
                if security == Security::Tls {
                    Security::Tls
                } else {
                    Security::StartTls
                }
            );
        }
        // A different port is a different service: STARTTLS, the standard.
        let found = referral("sieve://b.example.com:2000").endpoint(&referrer(4190, Security::Tls));
        assert_eq!(found.security, Security::StartTls);
        assert_eq!((found.host.as_str(), found.port), ("b.example.com", 2000));
    }
}
