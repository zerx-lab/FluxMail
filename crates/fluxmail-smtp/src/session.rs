//! One SMTP submission session: connecting, signing in, and the mail
//! transactions that follow.

use std::io::{self, BufWriter, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    Envelope, Interrupt, Login, RemoteError, RemoteErrorKind, SmtpFinalReply, SmtpTransfer,
    Submission, SubmissionFeatures, sasl, smtp_final_reply,
};
use fluxmail_net::{ClientIdentity, Network, Timeouts, Transport};
use fluxmail_proto::{Endpoint, Security};

use crate::auth;
use crate::body::Body;
use crate::capabilities::Capabilities;
use crate::error::{
    Stage, before_handoff, classify, from_connect, from_io, invalid, no_connection, protocol,
    refusal, status_of, too_many_recipients, transaction_refusal, unsupported, url_refusal,
};
use crate::plan::Plan;
use crate::reply::Reply;
use crate::transport::Link;
use crate::wire::Wire;

/// How long `QUIT` waits for the goodbye at most.
const QUIT_WAIT: Duration = Duration::from_secs(5);

/// Multiplier for the final delivery reply (RFC 5321 section 4.5.3.2.6).
const DELIVERY_TIMEOUT_MULTIPLIER: u32 = 10;

/// The most bytes one `BDAT` chunk (RFC 3030) carries. The server takes
/// each in turn and may refuse the message after any of them, so a large
/// message is not sent in full to a server that has already said no.
pub(crate) const CHUNK_SIZE: usize = 256 * 1024;

pub(crate) struct SmtpSession {
    wire: Wire,
    link: Arc<Link>,
    capabilities: Capabilities,
    /// How many recipients the server took before it refused the others for
    /// their number: the limit it did not announce.
    recipient_limit: Option<u32>,
    closed: bool,
}

/// Connects over `tcp` as `server` says, and signs in with `login`. TLS is
/// configured by `network` and offers `identity` to a server that asks for
/// a client certificate.
pub(crate) fn open(
    tcp: TcpStream,
    server: &Endpoint,
    login: &Login<'_>,
    network: &Network,
    identity: Option<&ClientIdentity>,
    timeouts: Timeouts,
    nonce: sasl::Nonce<'_>,
) -> Result<SmtpSession, RemoteError> {
    // The name this client gives itself: the local address, not the host's
    // name, which says more about the person than the server needs (RFC
    // 5321 section 4.1.3).
    let name = address_literal(tcp.local_addr().map_err(|e| from_io(&e))?.ip());
    let tls = || {
        network
            .tls(&server.host, server.port, identity)
            .map_err(from_connect)
    };
    let (mut wire, capabilities) = match server.security {
        Security::Tls => {
            let secure = Transport::tls(&tls()?, &server.host, tcp).map_err(from_connect)?;
            let mut wire = Wire::new(secure, timeouts)?;
            greeting(&mut wire)?;
            let capabilities = ehlo(&mut wire, &name)?;
            (wire, capabilities)
        }
        Security::StartTls => {
            let mut wire = Wire::new(Transport::plain(tcp), timeouts)?;
            greeting(&mut wire)?;
            let capabilities = ehlo(&mut wire, &name)?;
            if !capabilities.starttls {
                return Err(protocol(
                    "the server does not offer STARTTLS, so no credentials were sent",
                ));
            }
            let reply = wire.exchange(b"STARTTLS\r\n")?;
            if reply.code != 220 {
                return Err(refusal(
                    "the server refused STARTTLS, so no credentials were sent",
                    &reply,
                ));
            }
            wire.start_tls(&tls()?, &server.host)?;
            // What the server offered in the clear counts for nothing now.
            let capabilities = ehlo(&mut wire, &name)?;
            (wire, capabilities)
        }
        // Only a person's own configuration gets here: nothing encrypts the
        // connection, whatever the server offers.
        Security::Plain => {
            let mut wire = Wire::new(Transport::plain(tcp), timeouts)?;
            greeting(&mut wire)?;
            let capabilities = ehlo(&mut wire, &name)?;
            (wire, capabilities)
        }
    };
    // A server that lists no AUTH takes mail without sign-in (a relay for
    // the local network, say); one that needs it says so at `MAIL`.
    if capabilities.auth.advertised {
        auth::authenticate(&mut wire, login, server, &capabilities.auth, nonce)?;
    }
    Ok(SmtpSession {
        link: wire.link(),
        wire,
        capabilities,
        recipient_limit: None,
        closed: false,
    })
}

/// The local address as an SMTP address literal (RFC 5321 section 4.1.3).
fn address_literal(address: IpAddr) -> String {
    match address.to_canonical() {
        IpAddr::V4(v4) => format!("[{v4}]"),
        IpAddr::V6(v6) => format!("[IPv6:{v6}]"),
    }
}

/// The server's greeting: `220`, or why there is no service.
fn greeting(wire: &mut Wire) -> Result<(), RemoteError> {
    let reply = wire.read_reply()?;
    if reply.code == 220 {
        Ok(())
    } else {
        Err(refusal("the server does not take the connection", &reply))
    }
}

/// `EHLO`, or `HELO` for a server old enough not to know it (RFC 5321
/// section 4.1.1.1): such a server offers no extensions.
fn ehlo(wire: &mut Wire, name: &str) -> Result<Capabilities, RemoteError> {
    let reply = wire.exchange(format!("EHLO {name}\r\n").as_bytes())?;
    if reply.code == 250 {
        return Ok(Capabilities::parse(&reply));
    }
    if !(500..600).contains(&reply.code) {
        return Err(refusal("the server refused EHLO", &reply));
    }
    let reply = wire.exchange(format!("HELO {name}\r\n").as_bytes())?;
    if reply.code == 250 {
        Ok(Capabilities::default())
    } else {
        Err(refusal("the server refused HELO", &reply))
    }
}

impl Submission for SmtpSession {
    fn features(&self) -> SubmissionFeatures {
        let announced = self.capabilities.features();
        SubmissionFeatures {
            max_recipients: self.recipient_limit.or(announced.max_recipients),
            ..announced
        }
    }

    fn send(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError> {
        if self.closed {
            return Err(before_handoff(no_connection("the session is closed")));
        }
        let outcome = self.transact(envelope, message);
        self.settle(outcome)
    }

    fn send_url(
        &mut self,
        envelope: &Envelope,
        url: &str,
        message: &[u8],
    ) -> Result<(), RemoteError> {
        if self.closed {
            return Err(before_handoff(no_connection("the session is closed")));
        }
        if !self.capabilities.burl_imap {
            return Err(unsupported("the server does not offer BURL with IMAP URLs"));
        }
        if !url.is_ascii()
            || url
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte == b' ')
        {
            return Err(invalid(
                "the URL has a space, a control or a non-ASCII character",
            ));
        }
        let outcome = self.transact_url(envelope, url, message);
        self.settle(outcome)
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(Arc::clone(&self.link) as Arc<dyn Interrupt>)
    }

    fn quit(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if !self.wire.is_poisoned() {
            let wait = self.wire.timeouts().io.min(QUIT_WAIT);
            let said_goodbye = self
                .wire
                .set_read_timeout(wait)
                .and_then(|()| self.wire.exchange(b"QUIT\r\n"));
            drop(said_goodbye);
        }
        self.wire.close();
    }
}

/// The replies to the commands that open a transaction.
struct Opening {
    mail: Reply,
    /// One per recipient asked: all of them, unless the sender was refused
    /// and the rest never sent.
    recipients: Vec<Reply>,
    /// The reply to a pipelined `DATA`.
    data: Option<Reply>,
}

impl SmtpSession {
    /// What a message sent leaves behind: the session is used, stays ready
    /// for the next message when the server only refused this one, or ends.
    fn settle(&mut self, outcome: Result<(), RemoteError>) -> Result<(), RemoteError> {
        match &outcome {
            Ok(()) if !self.wire.is_poisoned() => {}
            // A refusal of this message leaves the session ready for the
            // next, unless the conversation fell out of step.
            Err(error) if keeps_session(error.kind) && !self.wire.is_poisoned() => {}
            _ => self.quit(),
        }
        outcome
    }

    /// Sends one message. The recipients are all or nothing: one refusal
    /// stops the transaction before any of the message is sent.
    fn transact(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError> {
        let body = Body::new(message);
        let plan = Plan::new(envelope, &body, &self.capabilities, self.wire.encrypted())?;
        let opening = self.open_transaction(&plan, !self.capabilities.chunking)?;

        if self.capabilities.chunking {
            self.send_chunks(&body)
        } else {
            self.send_data(&body, opening.data)
        }
    }

    /// Sends one message the server fetches from `url` (RFC 4468). The
    /// envelope goes as for [`transact`](Self::transact); no `DATA` is
    /// asked for, and `BURL` follows the replies to the recipients, so a
    /// refused recipient is known before the server is told to fetch.
    /// `message` is what the URL names: its size and bytes shape `MAIL FROM`.
    fn transact_url(
        &mut self,
        envelope: &Envelope,
        url: &str,
        message: &[u8],
    ) -> Result<(), RemoteError> {
        let body = Body::new(message);
        let plan = Plan::new(envelope, &body, &self.capabilities, self.wire.encrypted())?;
        self.open_transaction(&plan, false)?;
        self.hand_over(SmtpTransfer::Burl, |out, complete| {
            *complete = true;
            write!(out, "BURL {url} LAST\r\n")
        })
    }

    /// Names the sender and the recipients, all of whom the server has to
    /// take. `with_data` lets a server that pipelines have `DATA` along with
    /// them.
    fn open_transaction(
        &mut self,
        plan: &Plan<'_>,
        with_data: bool,
    ) -> Result<Opening, RemoteError> {
        let opening = if self.capabilities.pipelining {
            self.open_pipelined(plan, with_data)
        } else {
            self.open_in_turn(plan)
        }
        .map_err(before_handoff)?;
        self.check_opening(plan, &opening)?;
        Ok(opening)
    }

    /// Sends the sender, the recipients and, when `with_data`, `DATA` in
    /// one go, and reads all the replies (RFC 2920).
    fn open_pipelined(&mut self, plan: &Plan<'_>, with_data: bool) -> Result<Opening, RemoteError> {
        self.wire.write_with(|out| {
            out.write_all(plan.mail.as_bytes())?;
            for (_, command) in &plan.recipients {
                out.write_all(command.as_bytes())?;
            }
            if with_data {
                out.write_all(b"DATA\r\n")?;
            }
            Ok(())
        })?;
        let mail = self.wire.read_reply()?;
        let mut recipients = Vec::with_capacity(plan.recipients.len());
        for _ in &plan.recipients {
            recipients.push(self.wire.read_reply()?);
        }
        let data = if with_data {
            Some(self.wire.read_reply()?)
        } else {
            None
        };
        Ok(Opening {
            mail,
            recipients,
            data,
        })
    }

    /// Sends the sender and the recipients one command at a time, for a
    /// server that does not pipeline. A refused recipient does not stop the
    /// others being asked: the error names them all.
    fn open_in_turn(&mut self, plan: &Plan<'_>) -> Result<Opening, RemoteError> {
        let mail = self.wire.exchange(plan.mail.as_bytes())?;
        let mut recipients = Vec::with_capacity(plan.recipients.len());
        if mail.is_positive() {
            for (_, command) in &plan.recipients {
                recipients.push(self.wire.exchange(command.as_bytes())?);
            }
        }
        Ok(Opening {
            mail,
            recipients,
            data: None,
        })
    }

    /// Turns a refused sender or recipient into the error, and puts the
    /// server back to the start of a transaction.
    fn check_opening(&mut self, plan: &Plan<'_>, opening: &Opening) -> Result<(), RemoteError> {
        let failure = if opening.mail.is_positive() {
            let refused: Vec<(&str, &Reply)> = plan
                .recipients
                .iter()
                .zip(&opening.recipients)
                .filter(|(_, reply)| !reply.is_positive())
                .map(|((address, _), reply)| (*address, reply))
                .collect();
            if refused.is_empty() {
                return Ok(());
            }
            if let Some(limit) = recipient_limit(&opening.recipients) {
                self.recipient_limit = Some(limit);
            }
            recipients_error(&refused, plan.recipients.len())
        } else {
            transaction_refusal(
                "the server refused the sender",
                &opening.mail,
                Stage::Sender,
            )
        };
        // A `DATA` the server has accepted can only end with the message:
        // there is no way back to the start of a transaction but to hang
        // up, and the server drops what it never got.
        if opening.data.as_ref().is_some_and(|reply| reply.code == 354) {
            self.wire.poison();
        } else {
            self.reset();
        }
        Err(failure)
    }

    /// `DATA`: the message, dot-stuffed as it is written, and the reply to
    /// its end.
    fn send_data(&mut self, body: &Body<'_>, answered: Option<Reply>) -> Result<(), RemoteError> {
        let go_ahead = match answered {
            Some(reply) => reply,
            None => self.wire.exchange(b"DATA\r\n").map_err(before_handoff)?,
        };
        if go_ahead.code != 354 {
            let error =
                transaction_refusal("the server refused the message", &go_ahead, Stage::Message);
            self.reset();
            return Err(error);
        }
        self.hand_over(SmtpTransfer::Data, |out, complete| {
            body.write_text(out)?;
            *complete = true;
            out.write_all(body.end_of_data())
        })
    }

    /// `BDAT` (RFC 3030): the message in chunks as it is, with no
    /// dot-stuffing, the last of them marked as such. An empty message is
    /// one empty last chunk.
    fn send_chunks(&mut self, body: &Body<'_>) -> Result<(), RemoteError> {
        let mut chunks = body.as_bytes().chunks(CHUNK_SIZE).peekable();
        if chunks.peek().is_none() {
            return self.send_chunk(&[], true);
        }
        while let Some(chunk) = chunks.next() {
            self.send_chunk(chunk, chunks.peek().is_none())?;
        }
        Ok(())
    }

    /// One `BDAT` command with its chunk, and the reply to it. The reply
    /// to the last one is the delivery reply.
    fn send_chunk(&mut self, chunk: &[u8], last: bool) -> Result<(), RemoteError> {
        if last {
            return self.hand_over(SmtpTransfer::Bdat, |out, complete| {
                write!(out, "BDAT {} LAST\r\n", chunk.len())?;
                // The server has the message once it has the last octet of
                // the chunk, which for an empty one is the command itself.
                let (most, end) = chunk.split_at(chunk.len().saturating_sub(1));
                out.write_all(most)?;
                *complete = true;
                out.write_all(end)
            });
        }
        let reply = self
            .wire
            .write_with(|out| {
                write!(out, "BDAT {}\r\n", chunk.len())?;
                out.write_all(chunk)
            })
            .and_then(|()| self.wire.read_reply())
            .map_err(before_handoff)?;
        if reply.is_positive() {
            return Ok(());
        }
        // A failed chunk leaves the server refusing every `BDAT` until it
        // is reset.
        let error = transaction_refusal("the server refused the message", &reply, Stage::Message);
        self.reset();
        Err(error)
    }

    /// Writes the last of the message and reads the reply that settles its
    /// delivery. `fill` sets its flag right before it writes the bytes that
    /// complete the message: a write that fails sooner leaves the server
    /// with a part of the message, which it drops.
    fn hand_over(
        &mut self,
        transfer: SmtpTransfer,
        fill: impl FnOnce(&mut BufWriter<&mut Transport>, &mut bool) -> io::Result<()>,
    ) -> Result<(), RemoteError> {
        let mut complete = false;
        let written = self.wire.write_with(|out| fill(out, &mut complete));
        if !complete && let Err(error) = written {
            return Err(before_handoff(error));
        }
        self.finish_delivery(written, transfer)
    }

    /// A write failure can occur after the server has received the final
    /// bytes. Only a complete positive or negative reply resolves the handoff.
    fn finish_delivery(
        &mut self,
        written: Result<(), RemoteError>,
        transfer: SmtpTransfer,
    ) -> Result<(), RemoteError> {
        let observed = written
            .and_then(|()| self.read_delivery_reply())
            .map(|reply| (reply.code, reply));
        match smtp_final_reply(observed, transfer) {
            SmtpFinalReply::Accepted => Ok(()),
            SmtpFinalReply::Refused(reply) => {
                let error =
                    transaction_refusal("the server refused the message", &reply, Stage::Message);
                if !matches!(transfer, SmtpTransfer::Data) {
                    self.reset();
                }
                Err(error)
            }
            SmtpFinalReply::UrlRefused(reply) => {
                let error = url_refusal(&reply);
                self.reset();
                Err(error)
            }
            SmtpFinalReply::Unconfirmed(kind, reason) => {
                self.wire.poison();
                let detail = match reason {
                    Ok(reply) => format!("unexpected final reply: {reply}"),
                    Err(error) => error.message,
                };
                Err(RemoteError::new(
                    kind,
                    format!("delivery could not be confirmed: {detail}"),
                ))
            }
        }
    }

    /// The reply to the end of a message, which a server may take minutes
    /// to give.
    fn read_delivery_reply(&mut self) -> Result<Reply, RemoteError> {
        let timeouts = self.wire.timeouts();
        self.wire
            .set_read_timeout(timeouts.io.saturating_mul(DELIVERY_TIMEOUT_MULTIPLIER))?;
        let reply = self.wire.read_final_reply()?;
        if !self.wire.is_poisoned() {
            // A failure restoring the timeout closes the session. The
            // final reply still determines the result of this transaction.
            drop(self.wire.set_read_timeout(timeouts.io));
        }
        Ok(reply)
    }

    /// `RSET`, after a failed transaction. A server that does not answer
    /// it positively is out of step, and the session is done.
    fn reset(&mut self) {
        if !self
            .wire
            .exchange(b"RSET\r\n")
            .is_ok_and(|reply| reply.is_positive())
        {
            self.wire.poison();
        }
    }
}

/// How many recipients the server takes in one transaction, when `replies`
/// show it: it took the first ones and refused every other for the number.
fn recipient_limit(replies: &[Reply]) -> Option<u32> {
    let taken = replies
        .iter()
        .take_while(|reply| reply.is_positive())
        .count();
    let refused = replies.get(taken..)?;
    if taken == 0 || refused.is_empty() || !refused.iter().all(too_many_recipients) {
        return None;
    }
    u32::try_from(taken).ok()
}

/// The error for recipients the server refused. All of them are named;
/// the kind is that of the refusals when they agree, and a plain
/// [`RemoteErrorKind::Protocol`] when they differ, such as a temporary
/// refusal meeting a final one.
fn recipients_error(refused: &[(&str, &Reply)], asked: usize) -> RemoteError {
    let kinds: Vec<RemoteErrorKind> = refused
        .iter()
        .map(|(_, reply)| classify(reply, Stage::Recipient))
        .collect();
    let kind = match kinds.first() {
        Some(first) if kinds.iter().all(|kind| kind == first) => *first,
        _ => RemoteErrorKind::Protocol,
    };
    let named: Vec<String> = refused
        .iter()
        .map(|(address, reply)| format!("{address} ({reply})"))
        .collect();
    let error = RemoteError::new(
        kind,
        format!(
            "the server refused {} of {asked} recipients: {}",
            refused.len(),
            named.join("; ")
        ),
    );
    // The code the refusals share; refusals that differ have no one code.
    let status = refused
        .first()
        .and_then(|(_, reply)| status_of(reply))
        .filter(|first| {
            refused
                .iter()
                .all(|(_, reply)| status_of(reply).as_ref() == Some(first))
        });
    match status {
        Some(status) => error.with_status(status),
        None => error,
    }
}

/// Whether a session stays usable after a failed message of this `kind`:
/// it does for what the server or the message refused, but not when the
/// connection is lost or the server asked the client to go away or come
/// back later.
fn keeps_session(kind: RemoteErrorKind) -> bool {
    matches!(
        kind,
        RemoteErrorKind::Protocol
            | RemoteErrorKind::Unsupported
            | RemoteErrorKind::InvalidInput
            | RemoteErrorKind::Denied
            | RemoteErrorKind::OverQuota
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_names_itself_by_address() {
        assert_eq!(address_literal("192.0.2.7".parse().unwrap()), "[192.0.2.7]");
        assert_eq!(
            address_literal("2001:db8::1".parse().unwrap()),
            "[IPv6:2001:db8::1]"
        );
        // An IPv4 address that arrives in IPv6 clothes is named as IPv4.
        assert_eq!(
            address_literal("::ffff:192.0.2.7".parse().unwrap()),
            "[192.0.2.7]"
        );
    }

    #[test]
    fn refused_recipients_are_named_and_classified() {
        let reply = |code, text: &str| Reply {
            code,
            lines: vec![text.to_owned()],
        };
        let unknown = reply(550, "5.1.1 no such user");
        let busy = reply(451, "4.2.1 mailbox busy");
        let full = reply(552, "5.2.2 mailbox full");
        let error = recipients_error(&[("a@x.org", &unknown), ("b@y.org", &unknown)], 3);
        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains("2 of 3"), "{}", error.message);
        assert!(error.message.contains("a@x.org (550 5.1.1 no such user)"));
        assert!(error.message.contains("b@y.org"));
        let error = recipients_error(&[("a@x.org", &busy)], 1);
        assert_eq!(error.kind, RemoteErrorKind::Deferred);
        // Refusals of different kinds are only a refusal.
        let error = recipients_error(&[("a@x.org", &busy), ("b@y.org", &unknown)], 2);
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        let error = recipients_error(&[("a@x.org", &full), ("b@y.org", &unknown)], 2);
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }
}
