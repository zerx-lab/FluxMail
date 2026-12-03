//! Identities, offline composition and outbound commands.

mod deliver;

use fluxmail_proto::{
    Account, AccountId, AttachmentContent, ComposeId, Correspondent, Draft, EmailAddress, Event,
    Identity, IdentityFields, IdentityId, MailboxRole, MessageId, OutboxId, OutboxItem, OutboxKind,
    OutboxState,
};

use super::{Engine, keys};
use crate::compose::{self, File, Outgoing, Receipt, Reply};
use crate::shared::Locked;
use crate::{Error, NewOutbox, OutboxPhase, SecretSlot, Storage, parse};

pub(crate) use deliver::drain;

const MDN_SENT: &str = "$MDNSent";

impl Engine {
    pub(super) fn identities(&self) -> Result<Vec<Identity>, Error> {
        let mut storage = self.shared.lock()?;
        for account in storage.accounts()? {
            ensure_identity(&mut storage, &account)?;
        }
        Ok(storage.identities(None)?)
    }

    pub(super) fn outbox(&self) -> Result<Vec<OutboxItem>, Error> {
        outbox_items(&*self.shared.lock()?)
    }

    pub(super) fn add_identity(
        &self,
        account: AccountId,
        fields: IdentityFields,
    ) -> Result<(), Error> {
        let fields = identity_fields(fields)?;
        let mut storage = self.shared.lock()?;
        let account = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        ensure_identity(&mut storage, &account)?;
        storage.insert_identity(account.id, &fields)?;
        announce_identities(&storage, account.id)
    }

    pub(super) fn update_identity(
        &self,
        id: IdentityId,
        fields: IdentityFields,
    ) -> Result<(), Error> {
        let fields = identity_fields(fields)?;
        let mut storage = self.shared.lock()?;
        let identity = storage
            .update_identity(id, &fields)?
            .ok_or(Error::IdentityNotFound(id))?;
        announce_identities(&storage, identity.account)
    }

    pub(super) fn remove_identity(&self, id: IdentityId) -> Result<(), Error> {
        let _serial = self
            .shared
            .key_changes
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let mut storage = self.shared.lock()?;
        let identity = storage.identity(id)?.ok_or(Error::IdentityNotFound(id))?;
        if storage.identities(Some(identity.account))?.len() == 1 {
            return Err(invalid("an account's last identity cannot be removed"));
        }
        let signing = storage.dkim_setup(id)?.is_some();
        storage.delete_identity(id)?;
        let announced = announce_identities(&storage, identity.account);
        drop(storage);
        if signing {
            keys::forget_secret(&self.shared, SecretSlot::DkimKey(id));
        }
        announced
    }

    pub(super) fn send_message(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
    ) -> Result<(), Error> {
        self.queue_draft(draft, replaces, OutboxKind::Send, None)
    }

    pub(super) fn send_with_undo(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        seconds: u32,
    ) -> Result<(), Error> {
        if !(1..=86_400).contains(&seconds) {
            return Err(invalid(
                "the undo window must be between 1 and 86400 seconds",
            ));
        }
        self.queue_draft(draft, replaces, OutboxKind::Send, Some(seconds))
    }

    pub(super) fn save_draft(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
    ) -> Result<(), Error> {
        self.queue_draft(draft, replaces, OutboxKind::SaveDraft, None)
    }

    fn queue_draft(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        kind: OutboxKind,
        undo_seconds: Option<u32>,
    ) -> Result<(), Error> {
        let sending = kind == OutboxKind::Send;
        let (identity, reply) = {
            let mut storage = self.shared.lock()?;
            let account = configured(&*storage, draft.account)?;
            check_replacement(&*storage, draft.account, replaces)?;
            let reply = if let Some(id) = draft.reply_of {
                let links = storage
                    .message_links(id)?
                    .ok_or(Error::MessageNotFound(id))?;
                Some(Reply {
                    message_id: links.message_id.unwrap_or_default(),
                    in_reply_to: links.in_reply_to,
                    references: links.references,
                })
            } else {
                None
            };
            if let Some(id) = draft.forward_of
                && storage.message_location(id)?.is_none()
            {
                return Err(Error::MessageNotFound(id));
            }
            (
                choose_identity(&mut storage, &account, draft.identity)?,
                reply,
            )
        };

        let mut attachments = Vec::with_capacity(draft.attachments.len());
        for file in draft.attachments {
            let bytes = match file.content {
                AttachmentContent::Bytes(bytes) => bytes,
                AttachmentContent::Part { message, part } => self.attachment(message, part)?,
            };
            attachments.push((file.name, file.mime_type, file.content_id, bytes));
        }
        let date = self.shared.clock.now();
        let from = sender(&identity);
        validate_address(&from.address)?;
        let message_id = compose::new_message_id(&from.address);
        let outgoing = Outgoing {
            from,
            reply_to: identity.reply_to.map(|address| Correspondent {
                name: None,
                address: address.into(),
            }),
            to: draft.to,
            cc: draft.cc,
            bcc: draft.bcc,
            subject: draft.subject,
            text: if sending {
                sign_text(draft.text, &identity.signature)
            } else {
                draft.text
            },
            html: if sending {
                sign_html(draft.html, &identity.signature)
            } else {
                draft.html
            },
            files: attachments
                .iter_mut()
                .map(|(name, mime_type, content_id, bytes)| File {
                    name: std::mem::take(name),
                    mime_type: std::mem::take(mime_type),
                    content_id: content_id.take(),
                    data: bytes,
                })
                .collect(),
            reply,
            date,
            message_id,
            request_receipt: draft.request_receipt,
            autocrypt: None,
        };
        let envelope = compose::envelope(&outgoing);
        if sending {
            if envelope.recipients.is_empty() {
                return Err(invalid("a message needs at least one recipient"));
            }
            for recipient in outgoing.to.iter().chain(&outgoing.cc).chain(&outgoing.bcc) {
                validate_address(&recipient.address)?;
            }
        }
        let raw = keys::render_outgoing(
            &self.shared,
            draft.account,
            &outgoing,
            draft.protection,
            !sending,
        )?;
        self.enqueue(NewOutbox {
            compose: draft.compose,
            account: draft.account,
            kind,
            phase: undo_seconds.map_or(OutboxPhase::Ready, |seconds| OutboxPhase::UndoWindow {
                until: self.shared.clock.now().saturating_add(i64::from(seconds)),
            }),
            raw,
            envelope,
            subject: outgoing.subject,
            to: outgoing.to,
            replaces,
            reply_of: draft.reply_of,
            forward_of: draft.forward_of,
            receipt_for: None,
            queued_at: date,
        })
    }

    fn enqueue(&self, mut new: NewOutbox) -> Result<(), Error> {
        let account = new.account;
        // The message is final here, protection included: sign last.
        if new.kind == OutboxKind::Send {
            new.raw = self.dkim_sign(account, &new.envelope.from, new.raw)?;
        }
        let mut storage = self.shared.lock()?;
        configured(&*storage, account)?;
        check_replacement(&*storage, account, new.replaces)?;
        if let Some(id) = new.receipt_for
            && !receipt_pending(&*storage, id)?
        {
            return Err(invalid("a read receipt has already been queued or sent"));
        }
        storage.enqueue_outbox(new)?;
        announce_outbox(&storage)?;
        self.shared.wake(account);
        Ok(())
    }

    pub(super) fn cancel_outgoing(&self, id: OutboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        if let OutboxPhase::ServerPending {
            submission, until, ..
        } = entry.phase
        {
            storage.set_outbox_progress(
                id,
                None,
                Some(&OutboxPhase::ServerPending {
                    submission,
                    until,
                    cancel: true,
                }),
            )?;
            self.shared.wake(entry.item.account);
            return Ok(());
        }
        // The capability check has not started a submission and can still be undone.
        if entry.item.state == OutboxState::Working
            && !matches!(entry.phase, OutboxPhase::UndoWindow { .. })
        {
            return Err(invalid("the outbox entry is being worked on"));
        }
        if matches!(
            entry.phase,
            OutboxPhase::Ready | OutboxPhase::UndoWindow { .. } | OutboxPhase::LocalHold { .. }
        ) {
            return finish_cancel(&mut storage, id, entry.item.account);
        }
        storage.delete_outbox(id)?;
        announce_outbox(&storage)
    }

    pub(super) fn retry_outgoing(&self, id: OutboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        if !matches!(entry.item.state, OutboxState::Failed(_)) {
            return Err(invalid("only a failed outbox entry can be retried"));
        }
        let previous = match entry.phase {
            OutboxPhase::Submitting => Some(OutboxPhase::Ready),
            OutboxPhase::Appending(_) if entry.item.kind == OutboxKind::Send => {
                Some(OutboxPhase::Submitted)
            }
            OutboxPhase::Appending(_) => Some(OutboxPhase::Ready),
            _ => None,
        };
        storage.set_outbox_progress(id, Some(&OutboxState::Queued), previous.as_ref())?;
        announce_outbox(&storage)?;
        self.shared.wake(entry.item.account);
        Ok(())
    }

    pub(super) fn send_receipt(&self, message: MessageId) -> Result<(), Error> {
        let (account, from) = self.received_sender(message)?;
        let source = self.message_source(message)?;
        let listing = parse::listing(&source.raw);
        let to = listing
            .receipt_to
            .ok_or_else(|| invalid("the message did not request a read receipt"))?;
        validate_address(&to.address)?;
        let date = self.shared.clock.now();
        let message_id = compose::new_message_id(&from.address);
        let receipt = Receipt {
            from,
            to,
            subject: listing.subject,
            original_message_id: listing.message_id,
            original_recipient: listing.original_recipient,
            reporting_ua: Some("FluxMail".into()),
            date,
            message_id,
        };
        self.enqueue(NewOutbox {
            compose: ComposeId(0),
            account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: compose::receipt(&receipt),
            envelope: receipt.envelope(),
            subject: format!("Read: {}", receipt.subject),
            to: vec![receipt.to],
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: Some(message),
            queued_at: date,
        })
    }

    pub(super) fn unsubscribe(&self, message: MessageId) -> Result<(), Error> {
        let source = self.message_source(message)?;
        let unsub = parse::list_unsubscribe(&source.raw)
            .ok_or_else(|| invalid("the message does not offer an unsubscribe method"))?;
        let verification = if unsub.one_click
            && let Some(url) = unsub.url.as_deref()
        {
            match self.shared.list_verifier.permits_one_click(&source.raw) {
                Ok(true) => return Ok(self.shared.unsubscribe_http.post_one_click(url)?),
                result => result,
            }
        } else {
            Ok(false)
        };
        if let Some(mail) = unsub.mailto.as_deref().and_then(parse::mailto) {
            validate_address(&mail.address)?;
            let (account, from) = self.received_sender(message)?;
            let date = self.shared.clock.now();
            let outgoing = Outgoing {
                message_id: compose::new_message_id(&from.address),
                from,
                reply_to: None,
                to: vec![Correspondent {
                    name: None,
                    address: mail.address,
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: mail.subject.unwrap_or_default(),
                text: mail.body,
                html: None,
                files: Vec::new(),
                reply: None,
                date,
                request_receipt: false,
                autocrypt: None,
            };
            let envelope = compose::envelope(&outgoing);
            let raw = compose::build(&outgoing);
            return self.enqueue(NewOutbox {
                compose: ComposeId(0),
                account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw,
                envelope,
                subject: outgoing.subject,
                to: outgoing.to,
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: date,
            });
        }
        verification?;
        if unsub.one_click {
            return Err(invalid(
                "the one-click unsubscribe request has no verified signature",
            ));
        }
        Err(invalid(
            "the mailing list requires opening its unsubscribe page",
        ))
    }

    fn received_sender(&self, message: MessageId) -> Result<(AccountId, Correspondent), Error> {
        let mut storage = self.shared.lock()?;
        let location = storage
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?;
        let account = configured(&*storage, location.account)?;
        let identity = choose_identity(&mut storage, &account, None)?;
        let from = sender(&identity);
        validate_address(&from.address)?;
        Ok((account.id, from))
    }
}

/// Gives accounts from databases written before identities a stable default.
fn ensure_identity(storage: &mut Locked<'_>, account: &Account) -> Result<(), Error> {
    if storage.identities(Some(account.id))?.is_empty() {
        storage.insert_identity(
            account.id,
            &IdentityFields {
                name: account.display_name.clone(),
                address: account.address.clone(),
                reply_to: None,
                signature: String::new(),
                is_default: true,
            },
        )?;
        announce_identities(storage, account.id)?;
    }
    Ok(())
}

pub(super) fn receipt_pending(storage: &dyn Storage, id: MessageId) -> Result<bool, Error> {
    let Some(location) = storage.message_location(id)? else {
        return Ok(false);
    };
    Ok(!location
        .keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(MDN_SENT))
        && !storage
            .outbox(Some(location.account))?
            .iter()
            .any(|entry| entry.receipt_for == Some(id)))
}

pub(super) fn announce_outbox(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::OutboxChanged(outbox_items(&**storage)?));
    Ok(())
}

fn finish_cancel(storage: &mut Locked<'_>, id: OutboxId, account: AccountId) -> Result<(), Error> {
    if storage.delete_outbox(id)? {
        announce_outbox(storage)?;
        storage.publish(Event::OutgoingCanceled { id, account });
    }
    Ok(())
}

fn outbox_items(storage: &dyn Storage) -> Result<Vec<OutboxItem>, Error> {
    Ok(storage
        .outbox(None)?
        .into_iter()
        .map(|entry| entry.item)
        .collect())
}

fn announce_identities(storage: &Locked<'_>, account: AccountId) -> Result<(), Error> {
    storage.publish(Event::IdentitiesChanged {
        account,
        identities: storage.identities(Some(account))?,
    });
    Ok(())
}

fn choose_identity(
    storage: &mut Locked<'_>,
    account: &Account,
    id: Option<IdentityId>,
) -> Result<Identity, Error> {
    if let Some(id) = id {
        let identity = storage.identity(id)?.ok_or(Error::IdentityNotFound(id))?;
        if identity.account != account.id {
            return Err(Error::CrossAccount);
        }
        return Ok(identity);
    }
    ensure_identity(storage, account)?;
    storage
        .identities(Some(account.id))?
        .into_iter()
        .find(|identity| identity.is_default)
        .ok_or_else(|| invalid("the account has no default identity"))
}

fn identity_fields(mut fields: IdentityFields) -> Result<IdentityFields, Error> {
    fields.name = fields.name.trim().to_owned();
    if fields.name.chars().any(char::is_control) {
        return Err(Error::DisplayNameControlCharacters);
    }
    if fields.name.chars().count() > Engine::MAX_DISPLAY_NAME_CHARS {
        return Err(Error::DisplayNameTooLong);
    }
    validate_address(fields.address.as_str())?;
    if let Some(reply_to) = &fields.reply_to {
        validate_address(reply_to.as_str())?;
    }
    Ok(fields)
}

fn check_replacement(
    storage: &dyn Storage,
    account: AccountId,
    replaces: Option<MessageId>,
) -> Result<(), Error> {
    if let Some(id) = replaces {
        let location = storage
            .message_location(id)?
            .ok_or(Error::MessageNotFound(id))?;
        if location.account != account {
            return Err(Error::CrossAccount);
        }
        let mailbox = storage
            .mailbox(location.mailbox)?
            .ok_or(Error::MailboxNotFound(location.mailbox))?;
        if mailbox.mailbox.role != MailboxRole::Drafts && !location.flags.draft {
            return Err(invalid("only a draft can be replaced"));
        }
        if crate::ops::busy(storage, account)?.contains(&id) {
            return Err(Error::MessageBusy(id));
        }
    }
    Ok(())
}

fn configured(storage: &dyn Storage, id: AccountId) -> Result<Account, Error> {
    let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
    if account.settings.is_none() {
        return Err(Error::AccountNotConfigured(id));
    }
    Ok(account)
}

fn sender(identity: &Identity) -> Correspondent {
    Correspondent {
        name: (!identity.name.is_empty()).then(|| identity.name.clone()),
        address: identity.address.as_str().to_owned(),
    }
}

fn validate_address(address: &str) -> Result<(), Error> {
    let valid = EmailAddress::parse(address).is_ok()
        && address.trim().split_once('@').is_some_and(|(local, _)| {
            local.split('.').all(|atom| {
                !atom.is_empty()
                    && atom.chars().all(|ch| {
                        ch.is_alphanumeric()
                            || "!#$%&'*+-/=?^_`{|}~".contains(ch)
                            || (!ch.is_ascii() && !ch.is_whitespace() && !ch.is_control())
                    })
            })
        });
    if valid {
        Ok(())
    } else {
        Err(invalid("an outgoing mailbox address is invalid"))
    }
}

fn sign_text(text: Option<String>, signature: &str) -> Option<String> {
    if signature.is_empty() {
        return text;
    }
    let mut text = text.unwrap_or_default();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str("-- \n");
    text.push_str(signature);
    Some(text)
}

fn sign_html(html: Option<String>, signature: &str) -> Option<String> {
    let mut html = html?;
    if !signature.is_empty() {
        html.push_str("<p>-- <br>");
        for ch in signature.chars() {
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '\n' => html.push_str("<br>"),
                '\r' => {}
                _ => html.push(ch),
            }
        }
        html.push_str("</p>");
    }
    Some(html)
}

fn invalid(message: &str) -> Error {
    Error::OutgoingInvalid(message.to_owned())
}

#[cfg(test)]
mod tests;
