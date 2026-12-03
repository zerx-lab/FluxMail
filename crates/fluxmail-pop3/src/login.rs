//! Everything between the greeting and the transaction state: `CAPA`, the
//! sign-in by each method, and the check that the server can tell messages
//! apart across sessions.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use fluxmail_engine::{Credential, Login, PopFeatures, RemoteError, RemoteErrorKind, sasl};
use fluxmail_proto::Endpoint;
use md5::{Digest, Md5};

use crate::capa::{Capabilities, MAX_CAPA, Method};
use crate::error::{protocol, rejected};
use crate::wire::{Conn, MAX_LISTING, Reply};

/// Asks for the server's capabilities. `None`: the server does not know
/// `CAPA` (RFC 2449) and answered `-ERR`.
pub(crate) fn capabilities(conn: &mut Conn) -> Result<Option<Capabilities>, RemoteError> {
    conn.send("CAPA")?;
    match conn.reply()? {
        Reply::Ok(_) => {
            let body = conn.body(0, MAX_CAPA)?;
            let capabilities = Capabilities::parse(&body);
            if capabilities.login_delay.is_some() {
                conn.set_login_delay(capabilities.login_delay);
            }
            Ok(Some(capabilities))
        }
        Reply::Err(_) => Ok(None),
        Reply::Continue(_) => {
            Err(conn.violation("the server asked for more where it should have answered"))
        }
    }
}

/// Signs in by `method`. `capabilities` are the server's, for `UTF8`;
/// `timestamp` is the greeting's, for `APOP`; `nonce` is where a SCRAM
/// client nonce comes from.
pub(crate) fn authenticate(
    conn: &mut Conn,
    capabilities: &Capabilities,
    method: Method,
    login: &Login<'_>,
    server: &Endpoint,
    timestamp: Option<&str>,
    nonce: sasl::Nonce<'_>,
) -> Result<(), RemoteError> {
    let secret = match login.credential {
        Credential::Password(secret) | Credential::Bearer(secret) => secret,
        // `EXTERNAL` sends no secret: the handshake presented it.
        Credential::ClientCertificate(_) => "",
    };
    let user = login.username;
    match method {
        Method::Password(mechanism) => {
            let exchange =
                sasl::Client::password(mechanism, user, secret, conn.channel_binding(), nonce)?;
            sasl_exchange(conn, mechanism.name(), exchange, false)
        }
        Method::XOAuth2 => {
            sasl_exchange(conn, "XOAUTH2", sasl::Client::xoauth2(user, secret)?, true)
        }
        Method::OAuthBearer => sasl_exchange(
            conn,
            "OAUTHBEARER",
            sasl::Client::oauthbearer(user, &server.host, server.port, secret)?,
            true,
        ),
        Method::External => sasl_exchange(conn, "EXTERNAL", sasl::Client::external("")?, false),
        Method::UserPass => {
            line_safe(user)?;
            line_safe(secret)?;
            enable_utf8(conn, capabilities, &[user, secret])?;
            conn.send(&format!("USER {user}"))?;
            conn.ok(true)?;
            conn.send(&format!("PASS {secret}"))?;
            conn.ok(true).map(drop)
        }
        Method::Apop => {
            line_safe(user)?;
            enable_utf8(conn, capabilities, &[user, secret])?;
            let mut digest = Md5::new();
            digest.update(timestamp.unwrap_or_default());
            digest.update(secret);
            let hex = digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            conn.send(&format!("APOP {user} {hex}"))?;
            conn.ok(true).map(drop)
        }
    }
}

/// Switches the server to UTF-8 (RFC 6856) when it offers to and `texts`
/// need it: `USER`, `PASS` and `APOP` carry ASCII only until then. The SASL
/// mechanisms are UTF-8 already. A server that refuses is signed in to
/// anyway: some take UTF-8 without the command, and one that does not
/// refuses the credentials with a better message than this could give.
fn enable_utf8(
    conn: &mut Conn,
    capabilities: &Capabilities,
    texts: &[&str],
) -> Result<(), RemoteError> {
    if !capabilities.utf8 || texts.iter().all(|text| text.is_ascii()) {
        return Ok(());
    }
    conn.send("UTF8")?;
    match conn.reply()? {
        Reply::Ok(_) | Reply::Err(_) => Ok(()),
        Reply::Continue(_) => {
            Err(conn.violation("the server asked for more where it should have answered"))
        }
    }
}

/// The most challenges a server may send in one exchange: SCRAM needs three.
const MAX_ROUNDS: usize = 8;

/// `AUTH mechanism` (RFC 5034) running the SASL exchange `exchange`. The
/// command goes without an initial response, which every server takes: the
/// server's empty challenge is answered with the client's first message
/// (see [`sasl::Client::starts_with_client`]), and each further challenge
/// (SCRAM's, `CRAM-MD5`'s, SCRAM's closing proof) is answered in turn.
///
/// For the OAuth mechanisms (`explains_errors`) a challenge after the first
/// response is the server explaining a failure (XOAUTH2, OAUTHBEARER); the
/// exchange acknowledges it so that the server goes on to say `-ERR`, and
/// the explanation joins the error.
fn sasl_exchange(
    conn: &mut Conn,
    mechanism: &str,
    mut exchange: sasl::Client,
    explains_errors: bool,
) -> Result<(), RemoteError> {
    conn.send(&format!("AUTH {mechanism}"))?;
    let mut explanation = None;
    for round in 0..MAX_ROUNDS {
        match conn.reply()? {
            Reply::Continue(challenge) => {
                let challenge = BASE64
                    .decode(challenge.trim())
                    .map_err(|_| conn.violation("the server's SASL challenge is not base64"))?;
                if explains_errors && round > 0 {
                    explanation = Some(describe(&challenge));
                }
                let response = exchange.respond(&challenge)?;
                conn.send(&BASE64.encode(response))?;
            }
            Reply::Ok(_) if round == 0 => {
                return Err(conn.violation("the server signed in without waiting for a response"));
            }
            // A server that says `+OK` without having proved that it knows
            // the password (SCRAM) is not the account's server.
            Reply::Ok(_) => return exchange.finish().map_err(RemoteError::from),
            Reply::Err(text) => {
                let mut error = conn.refusal(&text, true);
                if let Some(explanation) = explanation {
                    error.message = format!("{} ({explanation})", error.message);
                }
                return Err(error);
            }
        }
    }
    Err(conn.violation("the server went on and on with its challenges"))
}

/// The error challenge of an OAuth mechanism: a JSON text.
fn describe(challenge: &[u8]) -> String {
    String::from_utf8_lossy(challenge).into_owned()
}

/// A name or secret with a line break would end the command early and let
/// whoever chose it send another.
fn line_safe(value: &str) -> Result<(), RemoteError> {
    if value.contains(['\r', '\n']) {
        Err(rejected("the login name or password contains a line break"))
    } else {
        Ok(())
    }
}

/// What the signed-in server offers. A server without `UIDL` is refused:
/// the engine could not tell the messages it has downloaded from new ones.
pub(crate) fn features(conn: &mut Conn) -> Result<PopFeatures, RemoteError> {
    if let Some(capabilities) = capabilities(conn)? {
        return if capabilities.uidl {
            Ok(PopFeatures {
                pipelining: capabilities.pipelining,
                top: capabilities.top,
                uidl: true,
                login_delay: capabilities.login_delay,
                expire: capabilities.expire,
            })
        } else {
            Err(no_uidl())
        };
    }
    // The server knows no `CAPA`: try the command itself.
    conn.send("UIDL")?;
    match conn.reply()? {
        Reply::Ok(_) => {
            conn.body(0, MAX_LISTING)?;
            Ok(PopFeatures {
                uidl: true,
                ..PopFeatures::default()
            })
        }
        Reply::Err(text) => {
            let error = conn.refusal(&text, false);
            Err(if error.kind == RemoteErrorKind::Protocol {
                no_uidl()
            } else {
                error
            })
        }
        Reply::Continue(_) => {
            Err(conn.violation("the server asked for more where it should have answered"))
        }
    }
}

fn no_uidl() -> RemoteError {
    protocol(
        "the server does not support UIDL, so downloaded messages cannot be told from new ones",
    )
}
