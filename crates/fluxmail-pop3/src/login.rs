//! Everything between the greeting and the transaction state: `CAPA`, the
//! sign-in by each method, and the check that the server can tell messages
//! apart across sessions.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use fluxmail_engine::{Credential, Login, PopFeatures, RemoteError, RemoteErrorKind, sasl};
use fluxmail_proto::Endpoint;
use md5::{Digest, Md5};

use crate::capa::{Capabilities, MAX_CAPA, Method};
use crate::error::{from_err, protocol, rejected};
use crate::wire::{Conn, MAX_LISTING, Reply};

/// Asks for the server's capabilities. `None`: the server does not know
/// `CAPA` (RFC 2449) and answered `-ERR`.
pub(crate) fn capabilities(conn: &mut Conn) -> Result<Option<Capabilities>, RemoteError> {
    conn.send("CAPA")?;
    match conn.reply()? {
        Reply::Ok(_) => {
            let body = conn.body(0, MAX_CAPA)?;
            Ok(Some(Capabilities::parse(&body)))
        }
        Reply::Err(_) => Ok(None),
        Reply::Continue(_) => {
            Err(conn.violation("the server asked for more where it should have answered"))
        }
    }
}

/// Signs in by `method`. `timestamp` is the greeting's, for `APOP`.
pub(crate) fn authenticate(
    conn: &mut Conn,
    method: Method,
    login: &Login<'_>,
    server: &Endpoint,
    timestamp: Option<&str>,
) -> Result<(), RemoteError> {
    let (Credential::Password(secret) | Credential::Bearer(secret)) = login.credential;
    let user = login.username;
    match method {
        Method::Plain => sasl_exchange(conn, "PLAIN", &sasl::plain("", user, secret), b""),
        Method::XOAuth2 => sasl_exchange(conn, "XOAUTH2", &sasl::xoauth2(user, secret), b""),
        // RFC 7628: after an error challenge the client sends a single 0x01.
        Method::OAuthBearer => sasl_exchange(
            conn,
            "OAUTHBEARER",
            &sasl::oauthbearer(user, &server.host, server.port, secret),
            b"\x01",
        ),
        Method::UserPass => {
            line_safe(user)?;
            line_safe(secret)?;
            conn.send(&format!("USER {user}"))?;
            conn.ok(true)?;
            conn.send(&format!("PASS {secret}"))?;
            conn.ok(true).map(drop)
        }
        Method::Apop => {
            line_safe(user)?;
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

/// `AUTH mechanism` (RFC 5034), the response sent after the server's empty
/// challenge: servers differ on taking it with the command, and this works
/// with all of them. A server that answers with a second challenge is
/// explaining a failure (XOAUTH2, OAUTHBEARER); `abort` acknowledges it so
/// that the server goes on to say `-ERR`.
fn sasl_exchange(
    conn: &mut Conn,
    mechanism: &str,
    response: &[u8],
    abort: &[u8],
) -> Result<(), RemoteError> {
    conn.send(&format!("AUTH {mechanism}"))?;
    match conn.reply()? {
        Reply::Continue(_) => {}
        Reply::Err(text) => return Err(from_err(&text, true)),
        Reply::Ok(_) => {
            return Err(conn.violation("the server signed in without waiting for a response"));
        }
    }
    conn.send(&BASE64.encode(response))?;
    match conn.reply()? {
        Reply::Ok(_) => Ok(()),
        Reply::Err(text) => Err(from_err(&text, true)),
        Reply::Continue(challenge) => {
            conn.send(&BASE64.encode(abort))?;
            match conn.reply()? {
                Reply::Err(text) => {
                    let mut error = from_err(&text, true);
                    error.message = format!("{} ({})", error.message, explanation(&challenge));
                    Err(error)
                }
                Reply::Ok(_) | Reply::Continue(_) => {
                    Err(conn.violation("the server went on after a failed sign-in"))
                }
            }
        }
    }
}

/// The error challenge of an OAuth mechanism: a base64 JSON text.
fn explanation(challenge: &str) -> String {
    BASE64
        .decode(challenge)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_else(|| challenge.to_owned())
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
                pipelining: false,
                top: false,
                uidl: true,
            })
        }
        Reply::Err(text) => {
            let error = from_err(&text, false);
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
