//! `AUTHENTICATE` (RFC 5804 section 2.1) with the mechanisms mail servers
//! take: PLAIN for passwords, OAUTHBEARER and XOAUTH2 for OAuth tokens.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Credential, Login, RemoteError, sasl};
use fluxmail_proto::Endpoint;

use crate::capabilities::Capabilities;
use crate::error::{no_connection, protocol, rejected};
use crate::session::ManageSieveSession;
use crate::wire::{Command, Item, Status, Verdict};

/// Signs `session` in. The first response goes out with the command
/// (SASL-IR), so a password login takes one round trip. A server that
/// answers with a challenge instead (XOAUTH2 and OAUTHBEARER servers send
/// their error as one) gets an empty response, which ends the exchange with
/// the server's `NO`. Capabilities are read again afterwards: they may
/// differ once signed in.
pub(crate) fn authenticate(
    session: &mut ManageSieveSession,
    server: &Endpoint,
    login: &Login<'_>,
) -> Result<(), RemoteError> {
    let (mechanism, initial) = match login.credential {
        Credential::Password(password) => ("PLAIN", sasl::plain("", login.username, password)),
        Credential::Bearer(token) if session.capabilities.offers("OAUTHBEARER") => (
            "OAUTHBEARER",
            sasl::oauthbearer(login.username, &server.host, server.port, token),
        ),
        Credential::Bearer(token) => ("XOAUTH2", sasl::xoauth2(login.username, token)),
    };
    if !session.capabilities.offers(mechanism) {
        return Err(protocol(format!(
            "the server does not offer {mechanism} (it offers: {})",
            session.capabilities.mechanisms()
        )));
    }
    let command = Command::new("AUTHENTICATE")
        .string(mechanism)
        .string(&STANDARD.encode(initial))
        .into_bytes();
    let status = session.transact(|channel| {
        channel.send(&command)?;
        let mut answered = false;
        loop {
            match channel.item()? {
                Item::Status(status) => return Ok(status),
                Item::Line(_) => {
                    // An empty response answers the challenge; a second
                    // challenge is cancelled with `*`.
                    let reply: &[u8] = if answered { b"\"*\"\r\n" } else { b"\"\"\r\n" };
                    answered = true;
                    channel.send(reply)?;
                }
            }
        }
    })?;
    match status.verdict {
        Verdict::Ok => {}
        Verdict::No => return Err(refused_login(&status)),
        Verdict::Bye => {
            return Err(no_connection(format!(
                "the server ended the session: {}",
                status.describe()
            )));
        }
    }
    let response = session.call_ok("CAPABILITY", Command::new("CAPABILITY"))?;
    session.capabilities = Capabilities::parse(&response.lines);
    Ok(())
}

/// What a `NO` to `AUTHENTICATE` means: `TRYLATER` says the server cannot
/// log anyone in now; `ENCRYPT-NEEDED` and `AUTH-TOO-WEAK` fault the
/// connection or the mechanism, not the credentials; anything else is the
/// server refusing them.
fn refused_login(status: &Status) -> RemoteError {
    let reason = status.describe();
    if status.has_code("TRYLATER") {
        no_connection(format!(
            "the server cannot log anyone in right now: {reason}"
        ))
    } else if status.has_code("ENCRYPT-NEEDED") || status.has_code("AUTH-TOO-WEAK") {
        protocol(format!("the server refused the sign-in method: {reason}"))
    } else {
        rejected(format!("the server refused the login: {reason}"))
    }
}
