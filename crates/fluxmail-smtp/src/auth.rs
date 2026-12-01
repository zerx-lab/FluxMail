//! `AUTH` (RFC 4954): the mechanism for a credential, and the exchange.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Credential, Login, RemoteError, RemoteErrorKind, sasl};
use fluxmail_proto::Endpoint;

use crate::capabilities::AuthMechanisms;
use crate::error::{kind_of, protocol};
use crate::reply::Reply;
use crate::wire::Wire;

/// Where the answer to a refused sign-in is quoted at most.
const DETAIL_LIMIT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mechanism {
    Plain,
    Login,
    Xoauth2,
    OauthBearer,
}

impl Mechanism {
    fn name(self) -> &'static str {
        match self {
            Self::Plain => "PLAIN",
            Self::Login => "LOGIN",
            Self::Xoauth2 => "XOAUTH2",
            Self::OauthBearer => "OAUTHBEARER",
        }
    }

    /// The mechanism for `credential` among those `offered`. A password goes
    /// by PLAIN, else LOGIN; an OAuth token by XOAUTH2 (what Google,
    /// Microsoft and Yahoo accept), else OAUTHBEARER (RFC 7628).
    fn choose(credential: Credential<'_>, offered: &AuthMechanisms) -> Result<Self, RemoteError> {
        let chosen = match credential {
            Credential::Password(_) if offered.plain => Some(Self::Plain),
            Credential::Password(_) if offered.login => Some(Self::Login),
            Credential::Bearer(_) if offered.xoauth2 => Some(Self::Xoauth2),
            Credential::Bearer(_) if offered.oauthbearer => Some(Self::OauthBearer),
            _ => None,
        };
        chosen.ok_or_else(|| {
            let kind = match credential {
                Credential::Password(_) => "a password",
                Credential::Bearer(_) => "an OAuth token",
            };
            protocol(format!(
                "the server offers no way to sign in with {kind} (it offers: {})",
                offered.names()
            ))
        })
    }
}

/// Signs in with `login` using a mechanism from `offered`. A server that
/// refuses fails the call with [`RemoteErrorKind::Rejected`].
pub(crate) fn authenticate(
    wire: &mut Wire,
    login: &Login<'_>,
    server: &Endpoint,
    offered: &AuthMechanisms,
) -> Result<(), RemoteError> {
    let mechanism = Mechanism::choose(login.credential, offered)?;
    let (secret, initial) = match (mechanism, login.credential) {
        (Mechanism::Plain, Credential::Password(password)) => {
            // A NUL would move the boundary between the fields.
            if login.username.contains('\0') || password.contains('\0') {
                return Err(protocol("the sign-in has a NUL character in it"));
            }
            (password, Some(sasl::plain("", login.username, password)))
        }
        (Mechanism::Xoauth2, Credential::Bearer(token)) => {
            (token, Some(sasl::xoauth2(login.username, token)))
        }
        (Mechanism::OauthBearer, Credential::Bearer(token)) => (
            token,
            Some(sasl::oauthbearer(
                login.username,
                &server.host,
                server.port,
                token,
            )),
        ),
        (_, Credential::Password(password) | Credential::Bearer(password)) => (password, None),
    };

    // SMTP always takes the initial response on the AUTH line (RFC 4954
    // section 4); LOGIN has none to give.
    let mut command = format!("AUTH {}", mechanism.name());
    if let Some(initial) = initial {
        command.push(' ');
        command.push_str(&STANDARD.encode(initial));
    }
    command.push_str("\r\n");
    let mut reply = wire.exchange(command.as_bytes())?;

    let mut challenges = 0_u32;
    let mut failure = None;
    loop {
        if reply.code == 235 {
            return Ok(());
        }
        if reply.code != 334 {
            return Err(refused(&reply, failure.as_deref()));
        }
        let response = match mechanism {
            Mechanism::Login if challenges == 0 => STANDARD.encode(login.username),
            Mechanism::Login if challenges == 1 => STANDARD.encode(secret),
            // A server that refuses a bearer token sends the reason as a
            // challenge; the client answers with an empty response (XOAUTH2)
            // or `^A` (RFC 7628 section 3.2.3) to get the final error reply.
            Mechanism::Xoauth2 | Mechanism::OauthBearer if failure.is_none() => {
                failure = Some(describe(&reply));
                match mechanism {
                    Mechanism::OauthBearer => STANDARD.encode(b"\x01"),
                    _ => String::new(),
                }
            }
            _ => {
                // A challenge this mechanism has no answer to: cancel.
                let cancelled = wire.exchange(b"*\r\n")?;
                return Err(protocol(format!(
                    "the server asked for more than {} can give: {cancelled}",
                    mechanism.name()
                )));
            }
        };
        challenges += 1;
        reply = wire.exchange(format!("{response}\r\n").as_bytes())?;
    }
}

/// The reason in a bearer failure challenge: base64 of a JSON object
/// (`{"status":"401",...}`). It names no secret.
fn describe(challenge: &Reply) -> String {
    let encoded = challenge.lines.concat();
    let decoded = STANDARD.decode(encoded.trim()).unwrap_or_default();
    let text = String::from_utf8_lossy(&decoded);
    text.trim().chars().take(DETAIL_LIMIT).collect()
}

/// The error for a reply that is neither success nor a challenge.
fn refused(reply: &Reply, detail: Option<&str>) -> RemoteError {
    // 5.7.x is the security and policy class of RFC 3463: during sign-in it
    // is the credentials (or the right to use them) that are refused.
    let policy = reply.code >= 500 && reply.enhanced().is_some_and(|code| code.subject == 7);
    let kind = if policy {
        RemoteErrorKind::Rejected
    } else {
        kind_of(reply.code)
    };
    let mut message = format!("the server refused the sign-in: {reply}");
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        message.push_str(&format!(" ({detail})"));
    }
    RemoteError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(plain: bool, login: bool, xoauth2: bool, oauthbearer: bool) -> AuthMechanisms {
        AuthMechanisms {
            advertised: true,
            plain,
            login,
            xoauth2,
            oauthbearer,
        }
    }

    #[test]
    fn a_password_goes_by_plain_before_login() {
        let password = Credential::Password("pw");
        assert_eq!(
            Mechanism::choose(password, &offered(true, true, true, true)).unwrap(),
            Mechanism::Plain
        );
        assert_eq!(
            Mechanism::choose(password, &offered(false, true, true, true)).unwrap(),
            Mechanism::Login
        );
    }

    #[test]
    fn a_token_goes_by_xoauth2_before_oauthbearer() {
        let token = Credential::Bearer("t");
        assert_eq!(
            Mechanism::choose(token, &offered(true, true, true, true)).unwrap(),
            Mechanism::Xoauth2
        );
        assert_eq!(
            Mechanism::choose(token, &offered(true, true, false, true)).unwrap(),
            Mechanism::OauthBearer
        );
    }

    #[test]
    fn a_credential_the_server_cannot_take_is_a_protocol_error() {
        let error = Mechanism::choose(
            Credential::Password("pw"),
            &offered(false, false, true, true),
        )
        .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("XOAUTH2, OAUTHBEARER"),
            "{}",
            error.message
        );
        let error = Mechanism::choose(Credential::Bearer("t"), &offered(true, true, false, false))
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn refusals_of_the_sign_in_are_rejections() {
        let reply = |code, text: &str| Reply {
            code,
            lines: vec![text.to_owned()],
        };
        for code in [530, 534, 535, 538] {
            let error = refused(&reply(code, "no"), None);
            assert_eq!(error.kind, RemoteErrorKind::Rejected, "{code}");
        }
        // A policy refusal (5.7.x) is one too, whatever its code.
        let error = refused(&reply(550, "5.7.1 sign-in blocked"), None);
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
        // Syntax and mechanism problems are not.
        let error = refused(&reply(504, "5.5.4 unrecognized mechanism"), None);
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        // A temporary failure is worth another try.
        let error = refused(&reply(454, "4.7.0 try later"), None);
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn the_reason_of_a_bearer_failure_is_decoded() {
        let challenge = Reply {
            code: 334,
            lines: vec![STANDARD.encode(r#"{"status":"401","schemes":"Bearer"}"#)],
        };
        assert_eq!(
            describe(&challenge),
            r#"{"status":"401","schemes":"Bearer"}"#
        );
        let garbage = Reply {
            code: 334,
            lines: vec!["***".to_owned()],
        };
        assert_eq!(describe(&garbage), "");
    }
}
