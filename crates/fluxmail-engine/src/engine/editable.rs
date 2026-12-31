//! Editing again what was written here: the draft that a saved message, or
//! one waiting in the outbox, was made from.
//!
//! Both are finished RFC 5322 messages, so the draft is read back from one.
//! What the message does not say (its `Bcc` recipients, the message it
//! forwards, how the server is to deliver it) comes from the outbox entry;
//! a saved draft keeps the last of these in a header field.

pub(super) mod invitation;

use std::borrow::Cow;

use fluxmail_proto::{
    AccountId, AttachmentContent, Bytes, ComposeId, Correspondent, Draft, DraftSource,
    EditableDraft, EmailAddress, Identity, MessageId, NewAttachment, OutboxKind, Protection,
    QuotedBody, ScheduledSend,
};

use super::Engine;
use super::keys;
use super::outgoing::{
    check_available_draft, check_editable, check_replacement, configured, html_signature,
    text_signature,
};
use crate::compose::quote::{split_html, split_text, unsigned};
use crate::compose::{self, Delivery, HIDDEN_SUBJECT};
use crate::{CryptoError, Error, OutboxEntry, Storage, parse};

/// The message to take apart.
struct Written {
    account: AccountId,
    mailbox: String,
    raw: Vec<u8>,
    /// Its outbox entry; `None` for a saved draft.
    entry: Option<OutboxEntry>,
    replaces: Option<MessageId>,
}

/// What a message holds once its protection is opened.
struct Opened<'a> {
    /// The message, or the entity that was signed or encrypted.
    content: Cow<'a, [u8]>,
    /// The subject an encrypted message hides outside.
    subject: Option<String>,
    protection: Option<Protection>,
}

impl Engine {
    /// The draft `source` was made from, for the compose window `compose`.
    pub(super) fn editable_draft(
        &self,
        source: DraftSource,
        compose: ComposeId,
    ) -> Result<EditableDraft, Error> {
        let Written {
            account,
            mailbox,
            raw,
            entry,
            replaces,
        } = self.written(source)?;
        let head = parse::listing(&raw);
        let fields = parse::header_fields(&raw);
        let Opened {
            content,
            subject,
            protection,
        } = self.opened(account, &raw)?;
        let calendar = parse::calendar_alternative(&content).map_err(Error::NotEditable)?;
        let subject = match (subject, &entry) {
            (Some(subject), _) => subject,
            (None, Some(entry)) if head.subject == HIDDEN_SUBJECT => entry.item.subject.clone(),
            _ => head.subject,
        };
        let identity = self.writer(account, head.from.as_ref())?;
        if calendar.is_some()
            && (!parse::meeting_headers(&raw)
                || head.from.as_ref().is_none_or(|from| {
                    !compose::same_address(identity.address.as_str(), &from.address)
                })
                || entry.as_ref().is_some_and(|entry| {
                    entry.reply_of.is_some()
                        || entry.forward_of.is_some()
                        || entry.item.invitation_reply.is_some()
                        || !compose::same_address(identity.address.as_str(), &entry.envelope.from)
                }))
        {
            return Err(invitation::REFUSED);
        }
        // A removed alias may leave us with only a default identity. Preserve
        // the actual address until the writer selects its replacement. Drafts
        // without a From header still start with the default identity.
        let sender = head
            .from
            .as_ref()
            .map(|from| from.address.as_str())
            .or_else(|| entry.as_ref().map(|entry| entry.envelope.from.as_str()))
            .and_then(|address| EmailAddress::parse(address).ok())
            .filter(|address| !compose::same_address(identity.address.as_str(), address.as_str()))
            .unwrap_or_else(|| identity.address.clone());
        let (reply_of, forward_of) =
            self.originals(account, entry.as_ref(), head.in_reply_to.first())?;
        let mut bcc = fields.bcc;
        if let Some(entry) = &entry {
            add_blind(&mut bcc, entry, &head.to, &head.cc);
        }

        let body = parse::body(MessageId::new(0), &content);
        let whole = unix_lines(body.text.unwrap_or_default());
        let text_signature = text_signature(&identity.signature);
        let mut bare_quote = None;
        let (text, html, quoted_text, quoted_html) = match body.html.map(unix_lines) {
            Some(html) => {
                let signature =
                    html_signature(&identity.signature, identity.signature_html.as_deref())
                        .map(unix_lines);
                let (written, quote) = split_html(html.trim_end(), signature.as_deref());
                let quoted_text = quote.map(|quote| {
                    split_text(
                        &whole,
                        quote,
                        text_signature.as_deref(),
                        signature.as_deref(),
                    )
                });
                bare_quote = quoted_text.as_deref().zip(quote).and_then(|(text, html)| {
                    unsigned(text, html, text_signature.as_deref(), signature.as_deref())
                });
                (
                    parse::html_to_text(written).trim_end().to_owned(),
                    Some(written.to_owned()),
                    quoted_text,
                    quote.map(str::to_owned),
                )
            }
            None => {
                let written = whole.trim_end();
                let written = text_signature
                    .as_deref()
                    .and_then(|signature| written.strip_suffix(signature.trim_end()))
                    .unwrap_or(written);
                (written.trim_end().to_owned(), None, None, None)
            }
        };

        // Inline OpenPGP signs each file on its own, in a file beside it.
        let signed_files = protection.is_some_and(|option| option.inline && option.sign);
        let mut attachments = Vec::with_capacity(body.attachments.len());
        for file in &body.attachments {
            let signs_another = signed_files
                && file
                    .name
                    .as_deref()
                    .and_then(|name| name.strip_suffix(".sig"))
                    .is_some_and(|signed| {
                        body.attachments
                            .iter()
                            .any(|other| other.name.as_deref() == Some(signed))
                    });
            if signs_another {
                continue;
            }
            let data = parse::part(&content, &file.part)
                .ok_or(Error::NotEditable("a file of the message cannot be read"))?;
            attachments.push(NewAttachment {
                name: file.name.clone().unwrap_or_else(|| "attachment".to_owned()),
                mime_type: file.mime_type.clone(),
                content_id: file.content_id.clone().filter(|_| file.inline),
                content: AttachmentContent::Bytes(Bytes(data)),
            });
        }

        let reply_to = as_written(fields.reply_to)
            .into_iter()
            .next()
            .filter(|asked| {
                identity
                    .reply_to
                    .as_ref()
                    .is_none_or(|own| !compose::same_address(own.as_str(), &asked.address))
            });
        let headers = if entry.is_some() {
            parse::added_headers(&raw)
        } else {
            Vec::new()
        };
        let schedule = entry
            .as_ref()
            .and_then(|entry| entry.schedule)
            .map(|schedule| ScheduledSend {
                at: schedule.at,
                server_hold: schedule.server_hold,
            });
        let Delivery {
            dsn,
            require_tls,
            deliver_by,
        } = match entry {
            Some(entry) if entry.item.kind == OutboxKind::Send => Delivery {
                dsn: entry.envelope.dsn,
                require_tls: entry.envelope.require_tls,
                deliver_by: entry.envelope.deliver_by,
            },
            _ => parse::draft_delivery(&raw).unwrap_or_default(),
        };
        let mut edited = EditableDraft {
            draft: Draft {
                compose,
                account,
                identity: Some(identity.id),
                expected_sender: Some(sender.to_string()),
                expected_mailbox: Some(mailbox),
                to: as_written(head.to),
                cc: as_written(head.cc),
                bcc: as_written(bcc),
                subject,
                text: quoted_text,
                html: quoted_html,
                attachments,
                reply_of,
                forward_of,
                request_receipt: head.receipt_to.is_some(),
                protection,
                dsn,
                require_tls,
                priority: head.priority,
                sensitivity: head.sensitivity,
                reply_to,
                headers,
                invitation: None,
                deliver_by,
            },
            text,
            html,
            replaces,
            unsigned: bare_quote.map(|(text, html)| QuotedBody { text, html }),
            schedule,
        };
        if let Some(ics) = calendar {
            let event = body.invitation.ok_or(invitation::REFUSED)?;
            if self
                .shared
                .lock()?
                .invitation(account, &event.uid, "")?
                .is_some()
            {
                return Err(invitation::REFUSED);
            }
            invitation::restore(
                &mut edited,
                &identity,
                head.message_id.as_deref(),
                *event,
                &ics,
            )?;
        }
        Ok(edited)
    }

    fn written(&self, source: DraftSource) -> Result<Written, Error> {
        match source {
            DraftSource::Message(id) => {
                let (account, mailbox) = {
                    let storage = self.shared.lock()?;
                    let account = storage
                        .message_location(id)?
                        .ok_or(Error::MessageNotFound(id))?
                        .account;
                    check_available_draft(&*storage, account, Some(id))?;
                    (
                        account,
                        configured(&*storage, account)?.mailbox_fingerprint(),
                    )
                };
                Ok(Written {
                    account,
                    mailbox,
                    raw: self.message_source(id)?.raw.0,
                    entry: None,
                    replaces: Some(id),
                })
            }
            DraftSource::Outbox(id) => {
                let storage = self.shared.lock()?;
                let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
                check_editable(&entry)?;
                let raw = storage.outbox_raw(id)?.ok_or(Error::OutboxNotFound(id))?;
                let account = entry.item.account;
                // It may be gone, or no draft any more, since this was queued.
                let replaces = entry
                    .replaces
                    .filter(|_| check_replacement(&*storage, account, entry.replaces).is_ok());
                Ok(Written {
                    account,
                    mailbox: configured(&*storage, account)?.mailbox_fingerprint(),
                    raw,
                    replaces,
                    entry: Some(entry),
                })
            }
        }
    }

    /// Opens the message without learning anything from it. One that no key
    /// here opens is refused: a draft made of it would lose its text.
    fn opened<'a>(&self, account: AccountId, raw: &'a [u8]) -> Result<Opened<'a>, Error> {
        let outer = parse::security_headers(raw);
        let unprotected = Opened {
            content: Cow::Borrowed(raw),
            subject: None,
            protection: None,
        };
        if !outer.protected && !parse::inline_openpgp(&parse::body(MessageId::new(0), raw)) {
            return Ok(unprotected);
        }
        let sender = outer.sender.as_deref();
        let unreadable = || {
            Error::from(CryptoError::Unusable(
                "no usable key here opens the message to edit it".to_owned(),
            ))
        };
        let Some(found) = keys::open(&self.shared, account, raw, sender)? else {
            return if outer.protected {
                Err(unreadable())
            } else {
                Ok(unprotected)
            };
        };
        let security = found.security;
        let content = found
            .entity
            .filter(|_| !security.encrypted || security.decrypted)
            .ok_or_else(unreadable)?;
        let subject = parse::protected_headers(&content, sender, &security)
            .filter(|inner| inner.encrypted)
            .and_then(|inner| inner.subject);
        Ok(Opened {
            content: Cow::Owned(content),
            subject,
            protection: Some(Protection {
                scheme: security.scheme,
                sign: security.signature.is_some(),
                encrypt: security.encrypted,
                inline: !outer.protected,
            }),
        })
    }

    /// The identity that wrote a message `from` someone; the account's
    /// default when it is gone.
    fn writer(&self, account: AccountId, from: Option<&Correspondent>) -> Result<Identity, Error> {
        let mut own: Vec<Identity> = self
            .identities()?
            .into_iter()
            .filter(|identity| identity.account == account)
            .collect();
        let address = from.map_or("", |from| from.address.trim());
        let name = from.and_then(|from| from.name.as_deref()).unwrap_or("");
        // Two identities may share an address.
        own.sort_by_key(|identity| {
            let wrote = compose::same_address(identity.address.as_str(), address);
            (
                !wrote,
                !(wrote && identity.name == name),
                !identity.is_default,
            )
        });
        own.into_iter()
            .next()
            .ok_or(Error::AccountNotConfigured(account))
    }

    /// The messages held here that the message answers and forwards.
    fn originals(
        &self,
        account: AccountId,
        entry: Option<&OutboxEntry>,
        answers: Option<&String>,
    ) -> Result<(Option<MessageId>, Option<MessageId>), Error> {
        let storage = self.shared.lock()?;
        let held = |id: Option<MessageId>| match id {
            Some(id) => Ok::<_, Error>(storage.message_location(id)?.map(|_| id)),
            None => Ok(None),
        };
        let reply_of = match (held(entry.and_then(|entry| entry.reply_of))?, answers) {
            (None, Some(id)) => with_message_id(&*storage, account, id)?,
            (reply_of, _) => reply_of,
        };
        Ok((reply_of, held(entry.and_then(|entry| entry.forward_of))?))
    }
}

pub(super) fn with_message_id(
    storage: &dyn Storage,
    account: AccountId,
    id: &str,
) -> Result<Option<MessageId>, Error> {
    for mailbox in storage.mailboxes(Some(account))? {
        let found = storage.messages_by_message_id(mailbox.mailbox.id, &[id])?;
        if let Some(message) = found.into_values().flatten().next() {
            return Ok(Some(message));
        }
    }
    Ok(None)
}

/// Adds the recipients that only the envelope of `entry`, or a copy of their
/// own, names: a message on its way does not show them.
fn add_blind(
    bcc: &mut Vec<Correspondent>,
    entry: &OutboxEntry,
    to: &[Correspondent],
    cc: &[Correspondent],
) {
    let copies = entry.copies.iter().map(|copy| &copy.recipient);
    for address in entry.envelope.recipients.iter().chain(copies) {
        let named = to
            .iter()
            .chain(cc)
            .chain(bcc.iter())
            .any(|person| compose::same_address(&person.address, address));
        if !named {
            bcc.push(Correspondent {
                name: None,
                address: address.clone(),
            });
        }
    }
}

/// The people a message made here names, their addresses as they were typed:
/// the message has an international domain in ASCII.
fn as_written(mut people: Vec<Correspondent>) -> Vec<Correspondent> {
    for person in &mut people {
        person.address = compose::shown_address(&person.address).into_owned();
    }
    people
}

/// `text` with the line ends of a mail body turned to those of a draft.
fn unix_lines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text
    }
}
