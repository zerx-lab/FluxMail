//! Read receipts (MDN, RFC 8098): what the account does when a message asks
//! for one, the receipt the person sends, and the one the engine sends when
//! the person opens the message.

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, Event, MailboxRole, MessageId, OutboxKind, ReceiptKind,
    ReceiptPolicy,
};

use super::{Engine, enqueue, invalid, receipt_pending, validate_address};
use crate::compose::{self, Receipt};
use crate::parse::receipt::{self, ReceiptRequest};
use crate::{Error, NewOutbox, OutboxPhase};

impl Engine {
    /// What the account does with the read receipts it is asked for.
    pub(in crate::engine) fn receipt_policy(
        &self,
        account: AccountId,
    ) -> Result<ReceiptPolicy, Error> {
        let storage = self.shared.lock()?;
        storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        Ok(storage.receipt_policy(account)?)
    }

    pub(in crate::engine) fn set_receipt_policy(
        &self,
        account: AccountId,
        policy: ReceiptPolicy,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if !storage.set_receipt_policy(account, policy)? {
            return Err(Error::AccountNotFound(account));
        }
        storage.publish(Event::ReceiptPolicyChanged { account, policy });
        Ok(())
    }

    /// Queues the receipt that says the person displayed `message`.
    pub(in crate::engine) fn send_receipt(&self, message: MessageId) -> Result<(), Error> {
        self.send_disposition(message, ReceiptKind::Displayed)
    }

    /// Queues the receipt that says `kind` became of `message`, by the
    /// person's decision. Refused when the account never sends receipts,
    /// when the message asked for none, and when the request depends on an
    /// option the engine does not know: RFC 8098 section 2.2 lets only a
    /// failure notice answer that.
    pub(in crate::engine) fn send_disposition(
        &self,
        message: MessageId,
        kind: ReceiptKind,
    ) -> Result<(), Error> {
        let (account, from) = self.received_sender(message)?;
        if self.shared.lock()?.receipt_policy(account)? == ReceiptPolicy::Never {
            return Err(invalid("the account is set never to send read receipts"));
        }
        let request = self
            .receipt_request(message)?
            .ok_or_else(|| invalid("the message did not request a read receipt"))?;
        if kind != ReceiptKind::Failed && !request.required_options.is_empty() {
            return Err(invalid(
                "the receipt depends on an option the engine does not understand, so only a failure notice may answer it",
            ));
        }
        self.queue_receipt(account, from, message, request, kind, false)
    }

    /// The person opened `message` for the first time: sends its receipt
    /// when the account's policy is to send them without asking and
    /// RFC 8098 section 2.1 allows it. The message is read by now, so a
    /// failure here is logged and nothing more.
    ///
    /// Opening is the one message marked read by [`Engine::set_flags`]:
    /// reading a body ([`Query::MessageBody`](fluxmail_proto::Query::MessageBody))
    /// changes no flag, so it sends nothing, and the page that shows the
    /// message marks it read afterwards.
    pub(in crate::engine) fn answer_opened(&self, message: MessageId) {
        if let Err(error) = self.send_automatic_receipt(message) {
            log::warn!("cannot send the read receipt of message {message}: {error}");
        }
    }

    fn send_automatic_receipt(&self, message: MessageId) -> Result<(), Error> {
        {
            let storage = self.shared.lock()?;
            let Some(location) = storage.message_location(message)? else {
                return Ok(());
            };
            if storage.receipt_policy(location.account)? != ReceiptPolicy::Always {
                return Ok(());
            }
            // Mail the person wrote, or that the account holds as spam or
            // rubbish, is no one's request to answer: a receipt to a
            // spammer only confirms the address.
            let role = storage
                .mailbox(location.mailbox)?
                .map(|stored| stored.mailbox.role);
            if matches!(
                role,
                Some(
                    MailboxRole::Drafts
                        | MailboxRole::Sent
                        | MailboxRole::Junk
                        | MailboxRole::Trash
                )
            ) {
                return Ok(());
            }
        }
        let (account, from) = self.received_sender(message)?;
        let Some(request) = self.receipt_request(message)? else {
            return Ok(());
        };
        if !request.automatic_allowed()
            || request.to.address.eq_ignore_ascii_case(&from.address)
            || !receipt_pending(&*self.shared.lock()?, message)?
        {
            return Ok(());
        }
        self.queue_receipt(
            account,
            from,
            message,
            request,
            ReceiptKind::Displayed,
            true,
        )
    }

    /// What `message` asks for; `None` when it asks for no receipt.
    fn receipt_request(&self, message: MessageId) -> Result<Option<ReceiptRequest>, Error> {
        let source = self.message_source(message)?;
        Ok(receipt::request(&source.raw))
    }

    /// Composes the receipt of `message` and queues it. `automatic`: the
    /// engine sends it without asking the person about this message.
    fn queue_receipt(
        &self,
        account: AccountId,
        from: Correspondent,
        message: MessageId,
        request: ReceiptRequest,
        kind: ReceiptKind,
        automatic: bool,
    ) -> Result<(), Error> {
        validate_address(&request.to.address)?;
        let date = self.shared.clock.now();
        let message_id = compose::new_message_id(&from.address);
        let receipt = Receipt {
            from,
            to: request.to,
            subject: request.subject,
            original_message_id: request.message_id,
            original_recipient: request.original_recipient,
            original_envelope_id: request.original_envelope_id,
            kind,
            automatic_action: false,
            sent_automatically: automatic,
            reporting_ua: Some("FluxMail".into()),
            date,
            message_id,
        };
        enqueue(
            &self.shared,
            NewOutbox {
                compose: ComposeId(0),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw: compose::receipt(&receipt),
                envelope: receipt.envelope(),
                subject: receipt.title(),
                to: vec![receipt.to],
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: Some(message),
                queued_at: date,
                schedule: None,
            },
        )
    }
}

#[cfg(test)]
mod tests;
