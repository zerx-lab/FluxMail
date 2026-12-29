//! `CAPA` (RFC 2449): what the server offers, and which way of signing in
//! follows from it.

use std::time::Duration;

use fluxmail_engine::{BearerMechanism, Credential, PopExpire, RemoteError, sasl};
use fluxmail_proto::OAuthSasl;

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
    /// `UTF8` (RFC 6856): the `UTF8` command, after which the server sends
    /// messages with UTF-8 headers as they are.
    pub(crate) utf8: bool,
    /// `LOGIN-DELAY seconds [USER]` (RFC 2449)
    pub(crate) login_delay: Option<Duration>,
    /// `EXPIRE NEVER|days [USER]` (RFC 2449)
    pub(crate) expire: Option<PopExpire>,
    /// `AUTH-RESP-CODE` (RFC 3206): a refusal of the credentials always
    /// carries the code `[AUTH]`.
    pub(crate) auth_codes: bool,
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
                "UTF8" => capabilities.utf8 = true,
                "AUTH-RESP-CODE" => capabilities.auth_codes = true,
                // A value that is not a number says nothing: the capability
                // is skipped rather than guessed at.
                "LOGIN-DELAY" => {
                    let seconds = words.next().and_then(|seconds| seconds.parse().ok());
                    capabilities.login_delay = seconds
                        .map(Duration::from_secs)
                        .or(capabilities.login_delay);
                }
                "EXPIRE" => {
                    let expire = words.next().and_then(|days| {
                        if days.eq_ignore_ascii_case("NEVER") {
                            Some(PopExpire::Never)
                        } else {
                            days.parse().ok().map(PopExpire::Days)
                        }
                    });
                    capabilities.expire = expire.or(capabilities.expire);
                }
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
    /// `AUTH` with a password mechanism (RFC 5034): SCRAM, `PLAIN`,
    /// `LOGIN` or `CRAM-MD5`.
    Password(sasl::Mechanism),
    /// `AUTH XOAUTH2`: Google, Microsoft, Yahoo.
    XOAuth2,
    /// `AUTH OAUTHBEARER` (RFC 7628)
    OAuthBearer,
    /// `AUTH EXTERNAL` (RFC 4422): the TLS client certificate is the proof.
    External,
    /// `USER` then `PASS`
    UserPass,
    /// `APOP` (RFC 1939): a digest over the greeting's timestamp.
    Apop,
}

/// The way to sign in with `credential` on a server with `capabilities`.
///
/// A password goes by the best way the server offers. Over an encrypted
/// connection: SCRAM, then `PLAIN` and `LOGIN`, `USER`/`PASS`, `CRAM-MD5`,
/// and `APOP` when the greeting carried a `timestamp`. Over one that is not,
/// the ways that keep the password off the wire come first: SCRAM,
/// `CRAM-MD5`, `APOP`, then `PLAIN`, `LOGIN` and `USER`/`PASS`. A token goes
/// by `XOAUTH2`, which every OAuth provider takes, else `OAUTHBEARER`. A
/// certificate goes by `EXTERNAL`.
pub(crate) fn choose(
    capabilities: &Capabilities,
    credential: Credential<'_>,
    timestamp: Option<&str>,
    protection: sasl::Protection,
) -> Result<Method, RemoteError> {
    match credential {
        Credential::Bearer(_) | Credential::OAuth { .. } => credential
            .bearer_mechanisms(BearerMechanism::XOAUTH2_FIRST)
            .iter()
            .find(|mechanism| capabilities.offers(mechanism.name()))
            .map(|mechanism| match mechanism {
                BearerMechanism::XOAuth2 => Method::XOAuth2,
                BearerMechanism::OAuthBearer => Method::OAuthBearer,
            })
            .ok_or_else(|| {
                protocol(match credential {
                    Credential::OAuth {
                        sasl: OAuthSasl::XOAuth2,
                        ..
                    } => "the server does not offer XOAUTH2, so OAuth sign-in is not possible",
                    Credential::OAuth {
                        sasl: OAuthSasl::OAuthBearer,
                        ..
                    } => "the server does not offer OAUTHBEARER, so OAuth sign-in is not possible",
                    _ => "the server offers no OAuth sign-in (XOAUTH2 or OAUTHBEARER)",
                })
            }),
        Credential::ClientCertificate(_) => {
            if capabilities.offers("EXTERNAL") {
                Ok(Method::External)
            } else {
                Err(protocol(
                    "the server does not offer EXTERNAL, so signing in with a client certificate is not possible",
                ))
            }
        }
        Credential::Password(_) => {
            let mut methods: Vec<Method> =
                sasl::password_mechanisms(|name| capabilities.offers(name), protection)
                    .into_iter()
                    .map(Method::Password)
                    .collect();
            let position = |wanted: fn(&Method) -> bool| {
                methods.iter().position(wanted).unwrap_or(methods.len())
            };
            if protection.encrypted {
                let before_cram =
                    position(|method| matches!(method, Method::Password(sasl::Mechanism::CramMd5)));
                if capabilities.user {
                    methods.insert(before_cram, Method::UserPass);
                }
                if timestamp.is_some() {
                    methods.push(Method::Apop);
                }
            } else {
                let before_exposed = position(|method| {
                    matches!(
                        method,
                        Method::Password(sasl::Mechanism::Plain | sasl::Mechanism::Login)
                    )
                });
                if timestamp.is_some() {
                    methods.insert(before_exposed, Method::Apop);
                }
                if capabilities.user {
                    methods.push(Method::UserPass);
                }
            }
            methods.first().copied().ok_or_else(|| {
                protocol("the server offers no password sign-in (AUTH, USER or APOP)")
            })
        }
    }
}

/// What to try once after the server refused the sign-in by `refused`: the
/// password itself, when the refusal
/// [leaves that open](sasl::Mechanism::password_may_still_be_right).
pub(crate) fn fallback(
    capabilities: &Capabilities,
    refused: Method,
    protection: sasl::Protection,
) -> Option<Method> {
    let Method::Password(mechanism) = refused else {
        return None;
    };
    if !mechanism.password_may_still_be_right(protection) {
        return None;
    }
    sasl::plain_password_mechanism(|name| capabilities.offers(name))
        .map(Method::Password)
        .or_else(|| capabilities.user.then_some(Method::UserPass))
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
                expire: Some(PopExpire::Days(31)),
                ..Capabilities::default()
            }
        );
        assert_eq!(caps(""), Capabilities::default());
        assert!(!caps("RESP-CODES\r\n").top);
    }

    #[test]
    fn parse_reads_login_delay_expire_and_utf8() {
        let parsed = caps("LOGIN-DELAY 900 USER\r\nexpire never\r\nUTF8 USER\r\n");
        assert_eq!(parsed.login_delay, Some(Duration::from_secs(900)));
        assert_eq!(parsed.expire, Some(PopExpire::Never));
        assert!(parsed.utf8);
        assert_eq!(caps("EXPIRE 0\r\n").expire, Some(PopExpire::Days(0)));
        assert_eq!(caps("EXPIRE 30 USER\r\n").expire, Some(PopExpire::Days(30)));
        // What cannot be read is no capability.
        let unreadable = caps("LOGIN-DELAY soon\r\nLOGIN-DELAY\r\nEXPIRE\r\nEXPIRE -1\r\n");
        assert_eq!(unreadable.login_delay, None);
        assert_eq!(unreadable.expire, None);
        assert!(!unreadable.utf8);
    }

    use sasl::Mechanism::{CramMd5, Login, Plain, ScramSha1, ScramSha256, ScramSha256Plus};

    const TLS: sasl::Protection = sasl::Protection {
        encrypted: true,
        channel_binding: false,
    };
    const CLEAR: sasl::Protection = sasl::Protection {
        encrypted: false,
        channel_binding: false,
    };

    #[test]
    fn password_under_tls_prefers_scram_then_plain_then_user_then_apop() {
        let password = Credential::Password("pw");
        let pick = |body: &str, timestamp| choose(&caps(body), password, timestamp, TLS);
        assert_eq!(
            pick(
                "USER\r\nSASL PLAIN SCRAM-SHA-1 SCRAM-SHA-256\r\n",
                Some("<1@h>")
            )
            .unwrap(),
            Method::Password(ScramSha256)
        );
        assert_eq!(
            pick("SASL PLAIN SCRAM-SHA-1\r\n", None).unwrap(),
            Method::Password(ScramSha1)
        );
        assert_eq!(
            pick("USER\r\nSASL PLAIN\r\n", Some("<1@h>")).unwrap(),
            Method::Password(Plain)
        );
        assert_eq!(
            pick("USER\r\nSASL LOGIN CRAM-MD5\r\n", None).unwrap(),
            Method::Password(Login)
        );
        // `USER` is as good as `PLAIN` here, and better than `CRAM-MD5`.
        assert_eq!(
            pick("USER\r\nSASL CRAM-MD5\r\n", Some("<1@h>")).unwrap(),
            Method::UserPass
        );
        assert_eq!(
            pick("SASL CRAM-MD5\r\n", Some("<1@h>")).unwrap(),
            Method::Password(CramMd5)
        );
        assert_eq!(pick("TOP\r\n", Some("<1@h>")).unwrap(), Method::Apop);
        assert_eq!(
            choose(&Capabilities::legacy(), password, None, TLS).unwrap(),
            Method::UserPass
        );
        let error = pick("TOP\r\n", None).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn password_without_encryption_prefers_what_keeps_it_off_the_wire() {
        let password = Credential::Password("pw");
        let pick = |body: &str, timestamp| choose(&caps(body), password, timestamp, CLEAR);
        assert_eq!(
            pick(
                "USER\r\nSASL PLAIN CRAM-MD5 SCRAM-SHA-256\r\n",
                Some("<1@h>")
            )
            .unwrap(),
            Method::Password(ScramSha256)
        );
        assert_eq!(
            pick("USER\r\nSASL PLAIN CRAM-MD5\r\n", Some("<1@h>")).unwrap(),
            Method::Password(CramMd5)
        );
        assert_eq!(
            pick("USER\r\nSASL PLAIN\r\n", Some("<1@h>")).unwrap(),
            Method::Apop
        );
        assert_eq!(
            pick("USER\r\nSASL PLAIN\r\n", None).unwrap(),
            Method::Password(Plain)
        );
        assert_eq!(pick("USER\r\n", None).unwrap(), Method::UserPass);
    }

    #[test]
    fn a_channel_binding_makes_the_plus_mechanisms_first() {
        let bound = sasl::Protection {
            encrypted: true,
            channel_binding: true,
        };
        assert_eq!(
            choose(
                &caps("SASL SCRAM-SHA-256 SCRAM-SHA-256-PLUS\r\n"),
                Credential::Password("pw"),
                None,
                bound
            )
            .unwrap(),
            Method::Password(ScramSha256Plus)
        );
    }

    #[test]
    fn token_prefers_xoauth2_and_never_falls_back_to_a_password_method() {
        let token = Credential::Bearer("t");
        assert_eq!(
            choose(&caps("SASL OAUTHBEARER XOAUTH2\r\n"), token, None, TLS).unwrap(),
            Method::XOAuth2
        );
        assert_eq!(
            choose(&caps("SASL PLAIN OAUTHBEARER\r\n"), token, None, TLS).unwrap(),
            Method::OAuthBearer
        );
        let error = choose(&caps("USER\r\nSASL PLAIN\r\n"), token, Some("<1@h>"), TLS).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn a_certificate_needs_external() {
        let certificate = Credential::ClientCertificate(fluxmail_engine::ClientCertificate {
            certificates: b"",
            private_key: "",
        });
        assert_eq!(
            choose(&caps("SASL PLAIN EXTERNAL\r\n"), certificate, None, TLS).unwrap(),
            Method::External
        );
        let error = choose(&caps("USER\r\nSASL PLAIN\r\n"), certificate, None, TLS).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }
}
