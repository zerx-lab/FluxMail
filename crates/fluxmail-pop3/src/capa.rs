//! `CAPA` (RFC 2449): what the server offers, and which way of signing in
//! follows from it.

use fluxmail_engine::{Credential, RemoteError};

use crate::error::protocol;

/// The most a `CAPA` answer may hold.
pub(crate) const MAX_CAPA: usize = 64 * 1024;

/// What a server announced.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// `TOP`
    pub(crate) top: bool,
    /// `UIDL`
    pub(crate) uidl: bool,
    /// `PIPELINING`
    pub(crate) pipelining: bool,
    /// `USER`: the `USER` and `PASS` commands.
    pub(crate) user: bool,
    /// `SASL` (RFC 5034): the mechanisms, in upper case.
    pub(crate) sasl: Vec<String>,
}

impl Capabilities {
    /// What to assume of a server that does not know `CAPA` (it predates
    /// RFC 2449): it takes `USER` and `PASS` and nothing else is known.
    pub(crate) fn legacy() -> Self {
        Self {
            user: true,
            ..Self::default()
        }
    }

    /// Reads the lines of a `CAPA` answer. Lines that are not text, and
    /// capabilities this client has no use for, are skipped.
    pub(crate) fn parse(body: &[u8]) -> Self {
        let mut capabilities = Self::default();
        for line in body.split(|byte| *byte == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else {
                continue;
            };
            let mut words = line.split_ascii_whitespace();
            let Some(name) = words.next() else {
                continue;
            };
            match name.to_ascii_uppercase().as_str() {
                "TOP" => capabilities.top = true,
                "UIDL" => capabilities.uidl = true,
                "PIPELINING" => capabilities.pipelining = true,
                "USER" => capabilities.user = true,
                "SASL" => capabilities.sasl.extend(words.map(str::to_ascii_uppercase)),
                _ => {}
            }
        }
        capabilities
    }

    fn offers(&self, mechanism: &str) -> bool {
        self.sasl.iter().any(|offered| offered == mechanism)
    }
}

/// How to prove the login to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    /// `AUTH PLAIN` (RFC 4616)
    Plain,
    /// `AUTH XOAUTH2`: Google, Microsoft, Yahoo.
    XOAuth2,
    /// `AUTH OAUTHBEARER` (RFC 7628)
    OAuthBearer,
    /// `USER` then `PASS`
    UserPass,
    /// `APOP` (RFC 1939): a digest over the greeting's timestamp.
    Apop,
}

/// The way to sign in with `credential` on a server with `capabilities`.
///
/// A password goes by `PLAIN` when the server offers it, else `USER`/`PASS`,
/// else `APOP` when the greeting carried a `timestamp`. A token goes by
/// `XOAUTH2`, which every OAuth provider takes, else `OAUTHBEARER`.
pub(crate) fn choose(
    capabilities: &Capabilities,
    credential: Credential<'_>,
    timestamp: Option<&str>,
) -> Result<Method, RemoteError> {
    match credential {
        Credential::Bearer(_) => {
            if capabilities.offers("XOAUTH2") {
                Ok(Method::XOAuth2)
            } else if capabilities.offers("OAUTHBEARER") {
                Ok(Method::OAuthBearer)
            } else {
                Err(protocol(
                    "the server offers no OAuth sign-in (XOAUTH2 or OAUTHBEARER)",
                ))
            }
        }
        Credential::Password(_) => {
            if capabilities.offers("PLAIN") {
                Ok(Method::Plain)
            } else if capabilities.user {
                Ok(Method::UserPass)
            } else if timestamp.is_some() {
                Ok(Method::Apop)
            } else {
                Err(protocol(
                    "the server offers no password sign-in (PLAIN, USER or APOP)",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::RemoteErrorKind;

    use super::*;

    fn caps(body: &str) -> Capabilities {
        Capabilities::parse(body.as_bytes())
    }

    #[test]
    fn parse_reads_what_the_client_uses() {
        let parsed = caps(
            "TOP\r\nuidl\r\nPIPELINING\r\nUSER\r\nSASL plain XOAUTH2\r\nEXPIRE 31\r\nIMPLEMENTATION x\r\n",
        );
        assert_eq!(
            parsed,
            Capabilities {
                top: true,
                uidl: true,
                pipelining: true,
                user: true,
                sasl: vec!["PLAIN".to_owned(), "XOAUTH2".to_owned()],
            }
        );
        assert_eq!(caps(""), Capabilities::default());
        assert!(!caps("RESP-CODES\r\n").top);
    }

    #[test]
    fn password_prefers_plain_then_user_then_apop() {
        let password = Credential::Password("pw");
        assert_eq!(
            choose(&caps("USER\r\nSASL PLAIN\r\n"), password, Some("<1@h>")).unwrap(),
            Method::Plain
        );
        assert_eq!(
            choose(&caps("USER\r\n"), password, Some("<1@h>")).unwrap(),
            Method::UserPass
        );
        assert_eq!(
            choose(&caps("TOP\r\n"), password, Some("<1@h>")).unwrap(),
            Method::Apop
        );
        assert_eq!(
            choose(&Capabilities::legacy(), password, None).unwrap(),
            Method::UserPass
        );
        let error = choose(&caps("TOP\r\n"), password, None).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn token_prefers_xoauth2_and_never_falls_back_to_a_password_method() {
        let token = Credential::Bearer("t");
        assert_eq!(
            choose(&caps("SASL OAUTHBEARER XOAUTH2\r\n"), token, None).unwrap(),
            Method::XOAuth2
        );
        assert_eq!(
            choose(&caps("SASL PLAIN OAUTHBEARER\r\n"), token, None).unwrap(),
            Method::OAuthBearer
        );
        let error = choose(&caps("USER\r\nSASL PLAIN\r\n"), token, Some("<1@h>")).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }
}
