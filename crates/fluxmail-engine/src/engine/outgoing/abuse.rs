//! Abuse reports (RFC 5965): the report the person sends about a message,
//! through the message's account like any other mail.

use fluxmail_proto::{AbuseKind, ComposeId, Correspondent, EmailAddress, MessageId, OutboxKind};

use super::{Engine, enqueue, invalid, validate_address};
use crate::compose::{self, AbuseReport};
use crate::parse;
use crate::{Error, NewOutbox, OutboxPhase};

impl Engine {
    /// The address `message` names for abuse reports, which is where
    /// [`report_abuse`](Self::report_abuse) sends one without `to`.
    pub(in crate::engine) fn abuse_contact(
        &self,
        message: MessageId,
    ) -> Result<Option<String>, Error> {
        Ok(parse::abuse_contact(&self.message_source(message)?.raw.0))
    }

    /// Queues the report of `message`: to `to`, else to the address the
    /// message's own header fields name for abuse reports. A message that
    /// names none is refused.
    pub(in crate::engine) fn report_abuse(
        &self,
        message: MessageId,
        kind: AbuseKind,
        to: Option<&EmailAddress>,
        comment: Option<&str>,
    ) -> Result<(), Error> {
        let (account, from) = self.received_sender(message)?;
        let source = self.message_source(message)?;
        let target = match to {
            Some(address) => address.as_str().to_owned(),
            None => parse::abuse_contact(&source.raw.0)
                .ok_or_else(|| invalid("the message names no address to report abuse to"))?,
        };
        validate_address(&target)?;
        let listing = parse::listing(&source.raw.0);
        let date = self.shared.clock.now();
        let report = AbuseReport {
            message_id: compose::new_message_id(&from.address),
            from,
            to: Correspondent {
                name: None,
                address: target,
            },
            kind,
            subject: listing.subject,
            comment: comment.map(str::to_owned),
            reporting_ua: format!("FluxMail/{}", env!("CARGO_PKG_VERSION")),
            original: &source.raw.0,
            original_sender: listing.from.map(|from| from.address),
            arrival: listing.date,
            date,
        };
        enqueue(
            &self.shared,
            NewOutbox {
                compose: ComposeId(0),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw: compose::abuse_report(&report),
                envelope: report.envelope(),
                subject: report.title(),
                to: vec![report.to],
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: date,
                schedule: None,
            },
        )
    }
}

#[cfg(test)]
mod tests;
