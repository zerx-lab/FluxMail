//! `AUTH` (RFC 4954): the mechanism for a credential, and the exchange.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{BearerMechanism, Credential, Login, RemoteError, RemoteErrorKind, sasl};
use fluxmail_proto::Endpoint;

use crate::capabilities::AuthMechanisms;
use crate::error::{kind_of, protocol};
use crate::reply::Reply;
use crate::wire::Wire;

/// Where the answer to a refused sign-in is quoted at most.
const DETAIL_LIMIT: usize = 300;
/// Maximum length of an AUTH command, including CRLF (RFC 4954 section 4).
/// The subsequent SASL response line has a different, mechanism-specific limit.
const AUTH_COMMAND_LIMIT: usize = 512;

/// A mechanism picked for a login, and the exchange that runs it.
struct Method {
    name: &'static str,
    exchange: sasl::Client,
    /// How many server challenges the mechanism has an answer to. One more
    /// is cancelled: a server that keeps asking would keep the client busy.
    challenges: u32,
    /// The server explains a refused token in a challenge (RFC 7628
    /// section 3.2.2), which is worth quoting.
    explains: bool,
    /// The password mechanism, when it is one.
    mechanism: Option<sasl::Mechanism>,
}

impl Method {
    /// The mechanism for `login` among those `offered`.
    ///
    /// A password goes by the best of what the server offers (see
    /// [`sasl::password_mechanisms`]: SCRAM, bound to the TLS channel when it
    /// can be, before `PLAIN` and `LOGIN` under TLS; the challenge-response
    /// ones first on a connection nothing protects). An OAuth token goes by
    /// XOAUTH2 (what Google, Microsoft and Yahoo accept), else OAUTHBEARER
    /// (RFC 7628). A TLS client certificate goes by `EXTERNAL`.
    fn choose(
        login: &Login<'_>,
        server: &Endpoint,
        offered: &AuthMechanisms,
        protection: sasl::Protection,
        binding: Option<sasl::ChannelBinding>,
        nonce: sasl::Nonce<'_>,
    ) -> Result<Self, RemoteError> {
        match login.credential {
            Credential::Password(password) => {
                let mechanisms = sasl::password_mechanisms(|name| offered.offers(name), protection);
                let mechanism = mechanisms
                    .first()
                    .copied()
                    .ok_or_else(|| no_way("a password", offered))?;
                Self::password(mechanism, login.username, password, binding, nonce)
            }
            credential @ (Credential::Bearer(token) | Credential::OAuth { token, .. }) => {
                let mechanism = credential
                    .bearer_mechanisms(BearerMechanism::XOAUTH2_FIRST)
                    .iter()
                    .copied()
                    .find(|mechanism| offered.offers(mechanism.name()))
                    .ok_or_else(|| no_way("an OAuth token", offered))?;
                Ok(Self {
                    name: mechanism.name(),
                    exchange: match mechanism {
                        BearerMechanism::XOAuth2 => sasl::Client::xoauth2(login.username, token)?,
                        BearerMechanism::OAuthBearer => sasl::Client::oauthbearer(
                            login.username,
                            &server.host,
                            server.port,
                            token,
                        )?,
                    },
                    challenges: 1,
                    explains: true,
                    mechanism: None,
                })
            }
            Credential::ClientCertificate(_) if offered.offers("EXTERNAL") => Ok(Self {
                name: "EXTERNAL",
                exchange: sasl::Client::external("")?,
                challenges: 0,
                explains: false,
                mechanism: None,
            }),
            Credential::ClientCertificate(_) => Err(no_way("a client certificate", offered)),
        }
    }

    /// `mechanism` proving `password`.
    fn password(
        mechanism: sasl::Mechanism,
        username: &str,
        password: &str,
        binding: Option<sasl::ChannelBinding>,
        nonce: sasl::Nonce<'_>,
    ) -> Result<Self, RemoteError> {
        Ok(Self {
            name: mechanism.name(),
            exchange: sasl::Client::password(mechanism, username, password, binding, nonce)?,
            challenges: match mechanism {
                sasl::Mechanism::Plain => 0,
                sasl::Mechanism::CramMd5 => 1,
                _ => 2,
            },
            explains: false,
            mechanism: Some(mechanism),
        })
    }
}

fn no_way(kind: &str, offered: &AuthMechanisms) -> RemoteError {
    protocol(format!(
        "the server offers no way to sign in with {kind} (it offers: {})",
        offered.names()
    ))
}

/// Signs in with `login` using a mechanism from `offered`; `nonce` is where a
/// SCRAM client nonce comes from. A server that refuses fails the call with
/// [`RemoteErrorKind::Rejected`]. When its refusal
/// [leaves open](sasl::Mechanism::password_may_still_be_right) that the
/// password is right, that gets one more try as it is.
pub(crate) fn authenticate(
    wire: &mut Wire,
    login: &Login<'_>,
    server: &Endpoint,
    offered: &AuthMechanisms,
    nonce: sasl::Nonce<'_>,
) -> Result<(), RemoteError> {
    // The handshake has run by now: the greeting and `EHLO` were read.
    let binding = wire.channel_binding();
    let protection = sasl::Protection {
        encrypted: wire.encrypted(),
        channel_binding: binding.is_some(),
    };
    let method = Method::choose(login, server, offered, protection, binding, nonce)?;
    let tried = method.mechanism;
    let Some(refusal) = run(wire, method)? else {
        return Ok(());
    };
    let Credential::Password(password) = login.credential else {
        return Err(refusal);
    };
    let Some(mechanism) = tried
        .filter(|tried| {
            refusal.kind == RemoteErrorKind::Rejected
                && tried.password_may_still_be_right(protection)
        })
        .and_then(|_| sasl::plain_password_mechanism(|name| offered.offers(name)))
    else {
        return Err(refusal);
    };
    let method = Method::password(mechanism, login.username, password, None, nonce)?;
    match run(wire, method) {
        Ok(None) => Ok(()),
        // A server that hangs up instead of hearing another try has still
        // refused the login.
        Err(error) if error.kind == RemoteErrorKind::Unreachable => Err(refusal),
        // Its answer to the password counts, also that it cannot check it
        // just now (454, RFC 4954 section 6).
        Ok(Some(error)) | Err(error) => Err(error),
    }
}

/// Runs `method`'s exchange. `Ok(Some(_))` is the server's refusal, after
/// which it takes another `AUTH`; `Err` leaves no such promise.
fn run(wire: &mut Wire, mut method: Method) -> Result<Option<RemoteError>, RemoteError> {
    // Send the initial response on the AUTH line only if it fits. Longer
    // credentials (notably OAuth tokens) must wait for an empty challenge.
    let mut command = format!("AUTH {}", method.name);
    let mut pending = None;
    if method.exchange.starts_with_client() {
        let initial = method.exchange.respond(&[])?;
        let encoded = if initial.is_empty() {
            "=".to_owned()
        } else {
            STANDARD.encode(initial)
        };
        if command.len() + 1 + encoded.len() + 2 <= AUTH_COMMAND_LIMIT {
            command.push(' ');
            command.push_str(&encoded);
        } else {
            pending = Some(encoded);
        }
    }
    command.push_str("\r\n");
    let mut reply = wire.exchange(command.as_bytes())?;
    if let Some(mut initial) = pending {
        if reply.code != 334 {
            return Ok(Some(refused(&reply, None)));
        }
        if !reply.lines.iter().all(|line| line.trim().is_empty()) {
            return Err(protocol("the server did not send an empty SASL challenge"));
        }
        initial.push_str("\r\n");
        reply = wire.exchange(initial.as_bytes())?;
    }

    let mut challenges = 0_u32;
    let mut failure = None;
    loop {
        if reply.code == 235 {
            // A server that says yes without having proved that it knows
            // the password (SCRAM) is not the account's server.
            method.exchange.finish()?;
            return Ok(None);
        }
        if reply.code != 334 {
            return Ok(Some(refused(&reply, failure.as_deref())));
        }
        if challenges >= method.challenges {
            // A challenge this mechanism has no answer to: cancel.
            let cancelled = wire.exchange(b"*\r\n")?;
            return Err(protocol(format!(
                "the server asked for more than {} can give: {cancelled}",
                method.name
            )));
        }
        // A server that refuses a bearer token sends the reason as a
        // challenge; the exchange answers as the RFCs ask (an empty line for
        // XOAUTH2, control-A for OAUTHBEARER) to get the final error reply.
        if method.explains && failure.is_none() {
            failure = Some(describe(&reply));
        }
        let challenge = STANDARD
            .decode(reply.lines.concat().trim())
            .map_err(|_| protocol("the server's SASL challenge is not base64"))?;
        let response = method.exchange.respond(&challenge)?;
        challenges += 1;
        reply = wire.exchange(format!("{}\r\n", STANDARD.encode(response)).as_bytes())?;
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
    use fluxmail_engine::ClientCertificate;
    use fluxmail_proto::Security;

    use super::*;
    use crate::capabilities::Capabilities;

    fn offered(mechanisms: &str) -> AuthMechanisms {
        Capabilities::parse(&Reply {
            code: 250,
            lines: vec!["mx".to_owned(), format!("AUTH {mechanisms}")],
        })
        .auth
    }

    fn server() -> Endpoint {
        Endpoint {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: Security::Tls,
        }
    }

    const ENCRYPTED: sasl::Protection = sasl::Protection {
        encrypted: true,
        channel_binding: false,
    };
    const BOUND: sasl::Protection = sasl::Protection {
        encrypted: true,
        channel_binding: true,
    };
    const OPEN: sasl::Protection = sasl::Protection {
        encrypted: false,
        channel_binding: false,
    };

    fn binding() -> Option<sasl::ChannelBinding> {
        Some(sasl::ChannelBinding {
            kind: "tls-exporter",
            data: vec![7; 32],
        })
    }

    fn chosen(
        credential: Credential<'_>,
        mechanisms: &str,
        protection: sasl::Protection,
    ) -> Result<&'static str, RemoteError> {
        let login = Login {
            username: "alice",
            credential,
        };
        let binding = protection.channel_binding.then(binding).flatten();
        Method::choose(
            &login,
            &server(),
            &offered(mechanisms),
            protection,
            binding,
            sasl::Nonce::Random,
        )
        .map(|method| method.name)
    }

    #[test]
    fn a_password_goes_by_plain_before_login_under_tls() {
        let password = Credential::Password("pw");
        assert_eq!(
            chosen(password, "PLAIN LOGIN XOAUTH2", ENCRYPTED).unwrap(),
            "PLAIN"
        );
        assert_eq!(
            chosen(password, "LOGIN XOAUTH2", ENCRYPTED).unwrap(),
            "LOGIN"
        );
        // The challenge-response mechanism with the weakest hash goes last.
        assert_eq!(
            chosen(password, "CRAM-MD5 LOGIN", ENCRYPTED).unwrap(),
            "LOGIN"
        );
    }

    #[test]
    fn a_password_goes_by_scram_when_offered_and_bound_to_the_channel_when_it_can_be() {
        let password = Credential::Password("pw");
        let all = "PLAIN SCRAM-SHA-1 SCRAM-SHA-256 SCRAM-SHA-256-PLUS";
        assert_eq!(chosen(password, all, ENCRYPTED).unwrap(), "SCRAM-SHA-256");
        assert_eq!(chosen(password, all, BOUND).unwrap(), "SCRAM-SHA-256-PLUS");
        assert_eq!(
            chosen(password, "PLAIN SCRAM-SHA-1", ENCRYPTED).unwrap(),
            "SCRAM-SHA-1"
        );
    }

    #[test]
    fn on_an_unprotected_connection_the_password_stays_off_the_wire_when_it_can() {
        let password = Credential::Password("pw");
        assert_eq!(
            chosen(password, "PLAIN LOGIN CRAM-MD5", OPEN).unwrap(),
            "CRAM-MD5"
        );
        assert_eq!(
            chosen(password, "PLAIN CRAM-MD5 SCRAM-SHA-256", OPEN).unwrap(),
            "SCRAM-SHA-256"
        );
        // Only the person's own choice of an unencrypted connection allows
        // the password to be shown.
        assert_eq!(chosen(password, "LOGIN PLAIN", OPEN).unwrap(), "PLAIN");
    }

    #[test]
    fn a_token_goes_by_xoauth2_before_oauthbearer() {
        let token = Credential::Bearer("t");
        assert_eq!(
            chosen(token, "PLAIN LOGIN XOAUTH2 OAUTHBEARER", ENCRYPTED).unwrap(),
            "XOAUTH2"
        );
        assert_eq!(
            chosen(token, "PLAIN LOGIN OAUTHBEARER", ENCRYPTED).unwrap(),
            "OAUTHBEARER"
        );
    }

    #[test]
    fn a_client_certificate_goes_by_external() {
        let certificate = Credential::ClientCertificate(ClientCertificate {
            certificates: b"",
            private_key: "",
        });
        assert_eq!(
            chosen(certificate, "PLAIN EXTERNAL", ENCRYPTED).unwrap(),
            "EXTERNAL"
        );
        let error = chosen(certificate, "PLAIN LOGIN", ENCRYPTED).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("client certificate"), "{error}");
    }

    #[test]
    fn a_credential_the_server_cannot_take_is_a_protocol_error() {
        let error =
            chosen(Credential::Password("pw"), "XOAUTH2 OAUTHBEARER", ENCRYPTED).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("XOAUTH2, OAUTHBEARER"),
            "{}",
            error.message
        );
        let error = chosen(Credential::Bearer("t"), "PLAIN LOGIN", ENCRYPTED).unwrap_err();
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
