//! `AUTHENTICATE` (RFC 5804 section 2.1): the mechanism for a credential,
//! and the exchange that runs it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{BearerMechanism, Credential, Login, RemoteError, sasl};
use fluxmail_proto::Endpoint;

use crate::capabilities::Capabilities;
use crate::error::{deferred, protocol, rejected};
use crate::session::{ManageSieveSession, ended};
use crate::wire::{Command, Item, Status, Token, Verdict, malformed};

/// A mechanism picked for a login, and the exchange that runs it.
struct Method {
    name: &'static str,
    exchange: sasl::Client,
    /// How many server challenges the mechanism has an answer to. One more
    /// is cancelled: a server that keeps asking would keep the client busy.
    challenges: u32,
}

impl Method {
    /// The mechanism for `login` among those the server offers.
    ///
    /// A password goes by the best of what the server offers (see
    /// [`sasl::password_mechanisms`]: SCRAM, bound to the TLS channel when it
    /// can be, before `PLAIN` and `LOGIN` under TLS; the challenge-response
    /// ones first on a connection nothing protects). An OAuth token goes by
    /// OAUTHBEARER (RFC 7628) when offered, else XOAUTH2. A TLS client
    /// certificate goes by `EXTERNAL`.
    fn choose(
        login: &Login<'_>,
        server: &Endpoint,
        offered: &Capabilities,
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
                let challenges = match mechanism {
                    sasl::Mechanism::Plain => 0,
                    sasl::Mechanism::CramMd5 => 1,
                    _ => 2,
                };
                Ok(Self {
                    name: mechanism.name(),
                    exchange: sasl::Client::password(
                        mechanism,
                        login.username,
                        password,
                        binding,
                        nonce,
                    )?,
                    challenges,
                })
            }
            credential @ (Credential::Bearer(token) | Credential::OAuth { token, .. }) => {
                let mechanism = credential
                    .bearer_mechanisms(BearerMechanism::OAUTHBEARER_FIRST)
                    .iter()
                    .copied()
                    .find(|mechanism| offered.offers(mechanism.name()))
                    .ok_or_else(|| no_way("an OAuth token", offered))?;
                Ok(Self {
                    name: mechanism.name(),
                    exchange: match mechanism {
                        BearerMechanism::OAuthBearer => sasl::Client::oauthbearer(
                            login.username,
                            &server.host,
                            server.port,
                            token,
                        )?,
                        BearerMechanism::XOAuth2 => sasl::Client::xoauth2(login.username, token)?,
                    },
                    challenges: 1,
                })
            }
            Credential::ClientCertificate(_) if offered.offers("EXTERNAL") => Ok(Self {
                name: "EXTERNAL",
                exchange: sasl::Client::external("")?,
                challenges: 0,
            }),
            Credential::ClientCertificate(_) => Err(no_way("a client certificate", offered)),
        }
    }
}

fn no_way(kind: &str, offered: &Capabilities) -> RemoteError {
    protocol(format!(
        "the server offers no way to sign in with {kind} (it offers: {})",
        offered.mechanisms()
    ))
}

/// A challenge or final message the server sent as a string: base64.
fn decode(text: &[u8]) -> Result<Vec<u8>, RemoteError> {
    STANDARD
        .decode(text.trim_ascii())
        .map_err(|_| protocol("the server's SASL message is not base64"))
}

/// A response line: the message as a quoted string (base64 needs no
/// escaping; an empty message is `""`).
fn response(message: &[u8]) -> Vec<u8> {
    format!("\"{}\"\r\n", STANDARD.encode(message)).into_bytes()
}

/// Signs `session` in; `nonce` is where a SCRAM client nonce comes from.
/// The first response goes out with the command (SASL-IR) when the
/// mechanism has one, so a password login takes one round trip. A server
/// answers with a challenge when it has more to say: SCRAM's first and last
/// messages, the error a refused XOAUTH2 or OAUTHBEARER token comes with. The
/// exchange answers as its RFC asks (an empty string ends an error report
/// with the server's `NO`), and a challenge it has no answer to is cancelled
/// with `*`. A SCRAM server may send its last message with its `OK`, as a
/// `SASL` response code; either way the server must have proved that it knows
/// the password. Capabilities are read again afterwards: they may differ once
/// signed in. A server that answers with `BYE` and a `REFERRAL` sends the
/// client to the server that holds the account's scripts instead.
pub(crate) fn authenticate(
    session: &mut ManageSieveSession,
    server: &Endpoint,
    login: &Login<'_>,
    nonce: sasl::Nonce<'_>,
) -> Result<SignIn, RemoteError> {
    // The handshake has run by now: the greeting was read.
    let binding = session.channel.channel_binding();
    let protection = sasl::Protection {
        encrypted: session.channel.encrypted(),
        channel_binding: binding.is_some(),
    };
    let mut method = Method::choose(
        login,
        server,
        &session.capabilities,
        protection,
        binding,
        nonce,
    )?;

    let mut command = Command::new("AUTHENTICATE").string(method.name);
    if method.exchange.starts_with_client() {
        let initial = method.exchange.respond(&[])?;
        command = command.string(&STANDARD.encode(initial));
    }
    let command = command.into_bytes();
    let status = session.transact(|channel| {
        channel.send(&command)?;
        channel.begin_response();
        let mut challenges = 0_u32;
        loop {
            match channel.item()? {
                Item::Status(status) => return Ok(status),
                Item::Line(line) => {
                    let [Token::Text(challenge)] = line.as_slice() else {
                        return Err(malformed("an authentication challenge is not one string"));
                    };
                    if challenges >= method.challenges {
                        channel.send(b"\"*\"\r\n")?;
                    } else {
                        let answer = method.exchange.respond(&decode(challenge)?)?;
                        channel.send(&response(&answer))?;
                    }
                    challenges += 1;
                }
            }
        }
    })?;
    match status.verdict {
        Verdict::Ok => {
            if let Some(last) = status.sasl() {
                method.exchange.respond(&decode(last)?)?;
            }
            // A server that says yes without having proved that it knows
            // the password (SCRAM) is not the account's server.
            method.exchange.finish()?;
        }
        Verdict::No => return Err(refused_login(&status)),
        Verdict::Bye => {
            return match status.referral() {
                Some(url) => Ok(SignIn::Referred(url)),
                None => Err(ended(&status)),
            };
        }
    }
    let response = session.call_ok("CAPABILITY", Command::new("CAPABILITY"))?;
    session.capabilities = Capabilities::parse(&response.lines);
    Ok(SignIn::Done)
}

/// What a `NO` to `AUTHENTICATE` means: `TRYLATER` says the server cannot
/// log anyone in now; `ENCRYPT-NEEDED` and `AUTH-TOO-WEAK` fault the
/// connection or the mechanism, not the credentials; anything else is the
/// server refusing them.
fn refused_login(status: &Status) -> RemoteError {
    let reason = status.describe();
    if status.has_code("TRYLATER") {
        deferred(format!(
            "the server cannot log anyone in right now: {reason}"
        ))
    } else if status.has_code("ENCRYPT-NEEDED") || status.has_code("AUTH-TOO-WEAK") {
        protocol(format!("the server refused the sign-in method: {reason}"))
    } else {
        rejected(format!("the server refused the login: {reason}"))
    }
}

/// How an `AUTHENTICATE` ended.
pub(crate) enum SignIn {
    /// The session is signed in.
    Done,
    /// The server said `BYE` with a `REFERRAL`: the URL of the server that
    /// holds the account's scripts.
    Referred(String),
}
