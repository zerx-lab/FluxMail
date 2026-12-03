//! Referrals and continuation references (RFC 4511 section 4.1.10): the LDAP
//! URLs of RFC 4516 a server points a client to, and which of them the
//! connector may follow.

use fluxmail_proto::{Directory, Security};

use crate::message::Scope;

/// The port of `ldap://` URLs.
const LDAP_PORT: u16 = 389;
/// The port of `ldaps://` URLs.
const LDAPS_PORT: u16 = 636;

/// Where a connection goes: the server and how the connection is protected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) security: Security,
}

impl Target {
    pub(crate) fn of(directory: &Directory) -> Self {
        Self {
            host: directory.host.clone(),
            port: directory.port,
            security: directory.security,
        }
    }
}

/// An LDAP URL, as far as a search follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reference {
    /// `ldaps://`.
    pub(crate) secure: bool,
    /// The server; empty for the server the URL came from.
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
    /// The base the search continues from, when the URL names one.
    pub(crate) base: Option<String>,
    pub(crate) scope: Option<Scope>,
    /// The filter in string form, when the URL has one.
    pub(crate) filter: Option<String>,
}

/// Parses `ldap://host:port/dn?attributes?scope?filter?extensions`. `None`
/// for another scheme and for a URL that does not parse; attributes and
/// extensions are not followed.
pub(crate) fn parse(url: &str) -> Option<Reference> {
    let (scheme, rest) = url.split_once("://")?;
    let secure = if scheme.eq_ignore_ascii_case("ldaps") {
        true
    } else if scheme.eq_ignore_ascii_case("ldap") {
        false
    } else {
        return None;
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = split_authority(authority)?;
    let mut parts = path.splitn(5, '?');
    let base = decoded(parts.next())?;
    let _attributes = parts.next();
    let scope = match parts.next().filter(|scope| !scope.is_empty()) {
        None => None,
        Some(scope) if scope.eq_ignore_ascii_case("base") => Some(Scope::Base),
        Some(scope) if scope.eq_ignore_ascii_case("one") => Some(Scope::One),
        Some(scope) if scope.eq_ignore_ascii_case("sub") => Some(Scope::Sub),
        Some(_) => return None,
    };
    let filter = decoded(parts.next())?;
    Some(Reference {
        secure,
        host,
        port,
        base,
        scope,
        filter,
    })
}

fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, rest) = bracketed.split_once(']')?;
        let port = match rest {
            "" => None,
            rest => Some(rest.strip_prefix(':')?),
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        None | Some("") => None,
        Some(port) => Some(port.parse::<u16>().ok().filter(|port| *port != 0)?),
    };
    let valid = host
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | ':'));
    valid.then(|| (host.to_owned(), port))
}

/// A part of the URL's path decoded; `Some(None)` for one that is absent or
/// empty, `None` for one that does not decode.
fn decoded(part: Option<&str>) -> Option<Option<String>> {
    match part.filter(|part| !part.is_empty()) {
        None => Some(None),
        Some(part) => percent_decode(part).map(Some),
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let high = rest.next().and_then(hex)?;
            let low = rest.next().and_then(hex)?;
            bytes.push(high << 4 | low);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

fn hex(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

/// What to do with a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Route {
    /// Search again on the connection that is open.
    Reuse,
    /// Connect to the target, sign in as before, and search.
    Connect(Target),
    /// Do not follow it, and why.
    Skip(&'static str),
}

/// Decides whether and how to follow `reference`, which `current` (the
/// connection that is open) delivered.
///
/// Credentials stay with the directory's own host: a reference to that
/// host is followed at the directory's port with the directory's security,
/// or over `ldaps`; any other reference, to another host or to a port of
/// this one that the person did not configure, is followed only when the
/// directory is searched anonymously, since no secret goes with it. A
/// reference never lowers the protection: a directory reached over TLS or
/// StartTLS is not followed to a plain connection.
pub(crate) fn route(
    directory: &Directory,
    current: &Target,
    reference: &Reference,
    anonymous: bool,
) -> Route {
    let host = if reference.host.is_empty() {
        current.host.clone()
    } else {
        reference.host.clone()
    };
    let port = reference.port.unwrap_or(if reference.secure {
        LDAPS_PORT
    } else {
        LDAP_PORT
    });
    let own_host = host.eq_ignore_ascii_case(&directory.host);
    let security = if reference.secure {
        Security::Tls
    } else if directory.security == Security::Tls && !(own_host && port == directory.port) {
        return Route::Skip("it would lower the connection's protection");
    } else {
        directory.security
    };
    let target = Target {
        host,
        port,
        security,
    };
    if target.host.eq_ignore_ascii_case(&current.host)
        && target.port == current.port
        && target.security == current.security
    {
        return Route::Reuse;
    }
    let configured = port == directory.port && security == directory.security;
    if anonymous || (own_host && (configured || reference.secure)) {
        Route::Connect(target)
    } else {
        Route::Skip("it leads away from the directory's host and the directory has a login")
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::DirectoryId;

    use super::*;

    fn directory(security: Security) -> Directory {
        Directory {
            id: DirectoryId::new(1),
            name: "Corp".to_owned(),
            host: "ldap.example.com".to_owned(),
            port: if security == Security::Tls { 636 } else { 389 },
            security,
            base_dn: "dc=example,dc=com".to_owned(),
            bind_dn: None,
            client_certificate: None,
            search: fluxmail_proto::DirectorySearch::default(),
        }
    }

    fn follow(directory: &Directory, url: &str, anonymous: bool) -> Route {
        route(
            directory,
            &Target::of(directory),
            &parse(url).unwrap(),
            anonymous,
        )
    }

    #[test]
    fn a_url_gives_its_server_base_scope_and_filter() {
        assert_eq!(
            parse("LDAPS://[::1]:1636/ou=a%20b,dc=x?cn?one?(mail=a%2ab)?e").unwrap(),
            Reference {
                secure: true,
                host: "::1".to_owned(),
                port: Some(1636),
                base: Some("ou=a b,dc=x".to_owned()),
                scope: Some(Scope::One),
                filter: Some("(mail=a*b)".to_owned()),
            }
        );
        assert_eq!(
            parse("ldap://").unwrap(),
            Reference {
                secure: false,
                host: String::new(),
                port: None,
                base: None,
                scope: None,
                filter: None,
            }
        );
        for url in [
            "http://a/",
            "ldapi://a/",
            "ldap://a:0/",
            "ldap://a:x/",
            "ldap://a b/",
            "ldap://a/dc=%zz",
            "ldap://a/dc=x??subordinates",
            "ldap://[::1/",
        ] {
            assert_eq!(parse(url), None, "{url}");
        }
    }

    #[test]
    fn credentials_stay_on_the_directorys_host() {
        let tls = directory(Security::Tls);
        // The server that is open, however the URL spells it.
        assert_eq!(
            follow(&tls, "ldaps://LDAP.example.com/dc=x", false),
            Route::Reuse
        );
        assert_eq!(
            follow(&tls, "ldap://ldap.example.com:636/dc=x", false),
            Route::Reuse
        );
        assert_eq!(follow(&tls, "ldaps:///dc=x", false), Route::Reuse);
        // The same host over ldaps on another port.
        assert_eq!(
            follow(&tls, "ldaps://ldap.example.com:1636/", false),
            Route::Connect(Target {
                host: "ldap.example.com".to_owned(),
                port: 1636,
                security: Security::Tls,
            })
        );
        // Another host: only without credentials.
        assert!(matches!(
            follow(&tls, "ldaps://other.example.com/", false),
            Route::Skip(_)
        ));
        assert!(matches!(
            follow(&tls, "ldaps://other.example.com/", true),
            Route::Connect(_)
        ));
        // The same host on a port the person did not configure.
        assert!(matches!(
            follow(
                &directory(Security::StartTls),
                "ldap://ldap.example.com:3389/",
                false
            ),
            Route::Skip(_)
        ));
    }

    #[test]
    fn a_reference_never_lowers_the_protection() {
        for security in [Security::Tls, Security::StartTls] {
            let encrypted = directory(security);
            let plain = follow(&encrypted, "ldap://ldap.example.com:1389/", true);
            if security == Security::Tls {
                assert!(matches!(plain, Route::Skip(_)), "{plain:?}");
            }
        }
        // A directory that needs StartTLS reaches other hosts the same way.
        assert_eq!(
            follow(
                &directory(Security::StartTls),
                "ldap://other.example.com/",
                true
            ),
            Route::Connect(Target {
                host: "other.example.com".to_owned(),
                port: 389,
                security: Security::StartTls,
            })
        );
        // A plain directory may be followed to ldaps.
        assert!(matches!(
            follow(
                &directory(Security::Plain),
                "ldaps://other.example.com/",
                true
            ),
            Route::Connect(Target {
                security: Security::Tls,
                ..
            })
        ));
    }
}
