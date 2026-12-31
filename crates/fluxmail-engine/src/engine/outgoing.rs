//! Identities, offline composition and outbound commands.

mod abuse;
mod deliver;
mod invitation;
mod receipt;
mod relay;
mod reply_activity;

use fluxmail_proto::{
    Account, AccountId, AttachmentContent, Bytes, ComposeId, Correspondent, DeliverBy,
    DeliverByMode, Draft, DraftHeader, EmailAddress, Event, FailureKind, Identity, IdentityFields,
    IdentityId, MailboxRole, MessageId, MessageSummary, OutboxId, OutboxItem, OutboxKind,
    OutboxState, Participant, ParticipantRole, ParticipationStatus, ServerSettings,
    SignaturePosition, UnsubscribeError, UnsubscribeMethod,
};
use mail_parser::html_to_text;

use std::collections::BTreeMap;
use std::sync::Arc;

use super::authentication::{arrival, receiving_hosts};
use super::dkim::dkim_sign;
use super::{Engine, keys};
use crate::compose::{self, Calendar, File, Outgoing, Reply};
use crate::driver::{self, Request};
use crate::invites;
use crate::ops;
use crate::shared::{Locked, Shared};
use crate::{
    Abandon, CopyState, CryptoError, Error, NewCopy, NewOutbox, OutboxCopy, OutboxEntry,
    OutboxPhase, RemoteError, RemoteErrorKind, Schedule, SecretSlot, Storage, SubmissionFeatures,
    parse,
};

use deliver::wake_at;
pub(crate) use deliver::{drain, drain_ahead};
pub(super) use relay::smtp_username;

const MDN_SENT: &str = "$MDNSent";

/// An explicit submission flow is rechecked under the same lock that
/// enqueues the message. A regular draft has no extra review to replay.
enum DraftCheck<'a> {
    Merge {
        first: Option<OutboxId>,
        mailbox: &'a str,
        contacts: Option<&'a mut super::contacts::MergeCheck>,
    },
    Reply(&'a fluxmail_proto::ReplyActivity),
    Revision(&'a fluxmail_proto::CalendarMeetingReview, i64),
}

enum Cancellation {
    Irreversible,
    RequestRemote,
    Busy,
    Undo,
    Discard,
}

fn cancellation(phase: &OutboxPhase, working: bool) -> Cancellation {
    match phase {
        OutboxPhase::ServerHeld { .. } => Cancellation::Irreversible,
        OutboxPhase::ServerPending { .. } => Cancellation::RequestRemote,
        // A worker querying capabilities has not reserved the send yet.
        OutboxPhase::UndoWindow { .. } => Cancellation::Undo,
        _ if working => Cancellation::Busy,
        OutboxPhase::Ready | OutboxPhase::LocalHold { .. } => Cancellation::Undo,
        _ => Cancellation::Discard,
    }
}

/// Whether a submission of the entry was started and its outcome not
/// recorded.
fn unanswered(entry: &OutboxEntry) -> bool {
    matches!(
        entry.phase,
        OutboxPhase::Submitting
            | OutboxPhase::Staged {
                submitting: true,
                ..
            }
    ) || entry
        .copies
        .iter()
        .any(|copy| copy.state == CopyState::Submitting)
}

/// Whether a server may have taken the message, or been asked to hold it,
/// without the answer having arrived. Once no worker has the entry any more,
/// it must not be called unsent: the person would write it again.
fn answer_lost(entry: &OutboxEntry) -> bool {
    !entry.item.accepted
        && (unanswered(entry) || matches!(entry.phase, OutboxPhase::HoldSubmitting { .. }))
}

/// Whether someone may have the message although no server said so. While a
/// worker has the entry, the answer is still awaited.
fn unconfirmed(entry: &OutboxEntry) -> bool {
    entry.uncertain
        || entry.item.unconfirmed_meeting()
        || entry.item.state != OutboxState::Working && answer_lost(entry)
}

/// Whether the engine made the entry itself: it confirms a receipt, answers
/// an invitation, leaves a list, follows a rule or the like. A person's own
/// mail has the id of the composer it was written in.
pub(super) fn made_by_engine(entry: &OutboxEntry) -> bool {
    entry.item.compose == ComposeId(0) || entry.receipt_for.is_some() || entry.filing.is_some()
}

/// Refuses an entry that is not the person's to write again: one the engine
/// made itself, one a server has or may have taken for someone, and one that
/// can no longer be taken back.
pub(super) fn check_editable(entry: &OutboxEntry) -> Result<(), Error> {
    if made_by_engine(entry) {
        return Err(Error::NotEditable(
            "the message was made by the mail program, not written by a person",
        ));
    }
    let working = entry.item.state == OutboxState::Working;
    if entry.item.accepted
        || matches!(
            cancellation(&entry.phase, working),
            Cancellation::Busy | Cancellation::Irreversible | Cancellation::RequestRemote
        )
    {
        return Err(Error::OutboxBusy(entry.item.id));
    }
    if unconfirmed(entry) {
        return Err(Error::OutboxUnconfirmed(entry.item.id));
    }
    Ok(())
}

/// What a message's list header lets the engine do to leave the list.
enum WayOut<U = String, M = parse::Mailto> {
    /// A one-click request (RFC 8058) to the URL, which the message's DKIM
    /// signature covers.
    OneClick(U),
    /// Mail the list.
    Mail(M),
    /// The list's page, for a person to open. `unsigned`: the list offered
    /// one-click, but the message's signature does not cover it.
    Page { url: U, unsigned: bool },
    /// The message names no way out.
    Nothing,
}

// Keep the payloads opaque: selecting a route must not change a URL, recipient
// or verifier error. An available mail route takes precedence over a DNS error.
fn select_way_out<U, M, E>(
    one_click: bool,
    url: Option<U>,
    mail: Option<M>,
    verified: Result<bool, E>,
) -> Result<WayOut<U, M>, E> {
    match (url, mail, verified) {
        (Some(url), _, Ok(true)) if one_click => Ok(WayOut::OneClick(url)),
        (_, Some(mail), _) => Ok(WayOut::Mail(mail)),
        (Some(_), None, Err(error)) if one_click => Err(error),
        (Some(url), None, _) => Ok(WayOut::Page {
            url,
            unsigned: one_click,
        }),
        (None, None, _) => Ok(WayOut::Nothing),
    }
}

/// A mail-only review may not silently turn into a POST or page visit,
/// even when the original message has a valid one-click signature.
fn eligible_list_url<U>(url: Option<U>, mail_only: bool, allowed: bool) -> Option<U> {
    if mail_only || !allowed { None } else { url }
}

/// How a send waits before it goes out.
#[derive(Clone, Copy)]
enum Hold {
    /// An undo window of this many seconds.
    Undo(u32),
    /// A time the person chose.
    Until(Schedule),
}

/// Whether the account's server delivers a message to its envelope alone, so
/// that a copy can go to one recipient. Gmail and Graph deliver to whoever
/// the headers name: each copy would go to the visible recipients again.
fn delivers_copies(settings: &ServerSettings) -> bool {
    settings.smtp().is_some() || matches!(settings, ServerSettings::Jmap(_))
}

/// A whole message as others may get it: whom it was copied to blindly is
/// not for them.
pub(super) fn without_blind(source: Bytes) -> Bytes {
    let stripped = match compose::without_blind(&source.0) {
        std::borrow::Cow::Owned(raw) => Some(raw),
        std::borrow::Cow::Borrowed(_) => None,
    };
    stripped.map_or(source, Bytes)
}

fn cannot_hide_recipients() -> Error {
    CryptoError::Unsupported(
        "S/MIME would show the Bcc recipients to everyone who gets the message, and this \
         account's server cannot send them a copy of their own: remove them from Bcc, or send \
         them a message of their own"
            .to_owned(),
    )
    .into()
}

/// Where a message goes on that some recipients have and the others are not
/// to get any more: as if the last group had been sent, to its Sent copy.
fn settled(phase: &OutboxPhase) -> OutboxPhase {
    match phase {
        // Whether this copy was stored is not known: it is looked for first.
        OutboxPhase::Staged {
            copy: copy @ OutboxCopy::Imap { uid: None, .. },
            ..
        } => OutboxPhase::Appending(Some(copy.clone())),
        OutboxPhase::Staged { copy, .. } => OutboxPhase::Filed(Some(copy.clone())),
        _ => OutboxPhase::Submitted,
    }
}

enum RetryPlan {
    Reject,
    Requeue,
    Reset(OutboxPhase),
}

/// Reopens only the work that lacked a checkpoint. A confirmed submission
/// whose append was interrupted goes back to filing, and a staged Sent copy
/// survives a retry of the submission itself.
fn retry_plan(
    phase: OutboxPhase,
    scheduled_at: Option<i64>,
    sending: bool,
    failed: bool,
) -> RetryPlan {
    if !failed {
        return RetryPlan::Reject;
    }
    let phase = match phase {
        // One that waits for a rate limit to pass is tried now: the person
        // asked for it.
        OutboxPhase::Submitting | OutboxPhase::LocalHold { limited: 1.., .. } => match scheduled_at
        {
            Some(until) => OutboxPhase::UndoWindow { until },
            None => OutboxPhase::Ready,
        },
        // The server may still hold the message: it is asked first.
        OutboxPhase::HoldSubmitting { until, unknown, .. } => OutboxPhase::HoldSubmitting {
            until,
            retry: true,
            unknown,
        },
        OutboxPhase::Staged {
            copy,
            submitting: true,
        } => OutboxPhase::Staged {
            copy,
            submitting: false,
        },
        OutboxPhase::Appending(_) => {
            if sending {
                OutboxPhase::Submitted
            } else {
                OutboxPhase::Ready
            }
        }
        _ => return RetryPlan::Requeue,
    };
    RetryPlan::Reset(phase)
}

impl Engine {
    pub(super) fn forwarded_message(&self, id: MessageId) -> Result<Bytes, Error> {
        Ok(without_blind(self.message_source(id)?.raw))
    }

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

    /// Adds an identity. A server that keeps its identities (JMAP) is asked
    /// to make it first, so that an address the person may not send as is
    /// refused here rather than at the first send; the identity is then
    /// bound to the server's. When the server cannot be reached or refuses,
    /// nothing changes here and the error is returned.
    pub(super) fn add_identity(
        &self,
        account: AccountId,
        fields: IdentityFields,
    ) -> Result<(), Error> {
        let fields = identity_fields(fields)?;
        let on_server = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .as_ref()
            .is_some_and(driver::identities_on_server);
        let remote = if on_server {
            Some(
                self.shared
                    .ask(account, Request::CreateIdentity(fields.clone()))?
                    .created()?,
            )
        } else {
            None
        };
        let mut storage = self.shared.lock()?;
        let account = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        ensure_identity(&mut storage, &account)?;
        match remote {
            Some(remote) => {
                // A sync between the server's answer and here may have
                // listed the identity, and stored it, already.
                let listed = storage
                    .identities(Some(account.id))?
                    .into_iter()
                    .find(|identity| identity.remote_id.as_deref() == Some(remote.as_str()));
                match listed {
                    Some(identity) => {
                        storage.update_identity(identity.id, &fields)?;
                    }
                    None => {
                        let identity = storage.insert_identity(account.id, &fields)?;
                        storage.bind_server_identity(identity.id, &remote)?;
                    }
                }
            }
            None => {
                storage.insert_identity(account.id, &fields)?;
            }
        }
        announce_identities(&storage, account.id)
    }

    /// Edits an identity. One the mail server keeps (`remote_id`) is written to
    /// the server first, so that its next sync keeps the edit; when the server
    /// cannot be reached or refuses, nothing changes here and the error
    /// is returned.
    pub(super) fn update_identity(
        &self,
        id: IdentityId,
        fields: IdentityFields,
    ) -> Result<(), Error> {
        let mut fields = identity_fields(fields)?;
        let current = self
            .shared
            .lock()?
            .identity(id)?
            .ok_or(Error::IdentityNotFound(id))?;
        if current.remote_id.is_some() {
            // The address is what the server knows the identity by.
            if !current
                .address
                .as_str()
                .eq_ignore_ascii_case(fields.address.as_str())
            {
                return Err(invalid(
                    "the address of an identity the mail server keeps cannot be changed",
                ));
            }
            fields.address = current.address.clone();
            let edited = Identity {
                id,
                account: current.account,
                name: fields.name.clone(),
                address: fields.address.clone(),
                reply_to: fields.reply_to.clone(),
                signature: fields.signature.clone(),
                signature_html: fields.signature_html.clone(),
                is_default: fields.is_default || current.is_default,
                remote_id: current.remote_id,
                signature_position: fields.signature_position,
            };
            self.shared
                .ask(current.account, Request::UpdateIdentity(edited))?
                .done()?;
        }
        let mut storage = self.shared.lock()?;
        let identity = storage
            .update_identity(id, &fields)?
            .ok_or(Error::IdentityNotFound(id))?;
        announce_identities(&storage, identity.account)
    }

    /// Removes an identity. One the mail server keeps is deleted there
    /// first (a server may keep it: JMAP identities have `mayDelete`); when
    /// the server cannot be reached or refuses, nothing changes here and
    /// the error is returned.
    pub(super) fn remove_identity(&self, id: IdentityId) -> Result<(), Error> {
        let server_side = {
            let storage = self.shared.lock()?;
            let identity = storage.identity(id)?.ok_or(Error::IdentityNotFound(id))?;
            if storage.identities(Some(identity.account))?.len() == 1 {
                return Err(invalid("an account's last identity cannot be removed"));
            }
            let on_server = storage
                .account(identity.account)?
                .and_then(|account| account.settings)
                .as_ref()
                .is_some_and(driver::identities_on_server);
            identity
                .remote_id
                .filter(|_| on_server)
                .map(|remote_id| (identity.account, remote_id))
        };
        if let Some((account, remote_id)) = server_side {
            self.shared
                .ask(account, Request::DestroyIdentity { remote_id })?
                .done()?;
        }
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

    /// Queues each of `drafts`, all of `account`, for sending, up to the
    /// first that is refused. The outbox is announced and the worker woken
    /// once for all that were queued.
    pub(super) fn send_all(
        &self,
        account: AccountId,
        drafts: impl IntoIterator<Item = Draft>,
        mut check: Option<super::contacts::MergeCheck>,
        queued: &mut Vec<OutboxId>,
    ) -> Result<(), Error> {
        // A worker can deliver the first row before the next is built.
        // The rest of this batch still belongs to that same mailbox.
        let mailbox = {
            let storage = self.shared.lock()?;
            let owner = configured(&*storage, account)?;
            driver::jmap::evidence_key(&*storage, &owner)?.ok_or(Error::RecordMailboxUnknown)?
        };
        let result = drafts.into_iter().try_for_each(|draft| {
            let (item, _) = self.store_draft(
                draft,
                None,
                OutboxKind::Send,
                None,
                None,
                Some(DraftCheck::Merge {
                    first: queued.first().copied(),
                    mailbox: &mailbox,
                    contacts: check.as_mut(),
                }),
            )?;
            // Record the committed prefix even when the final announcement
            // fails, or a worker has already filed and removed this entry.
            queued.push(item.id);
            Ok(())
        });
        if !queued.is_empty() {
            announce_queued(&self.shared, account)?;
        }
        result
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
        self.queue_draft(draft, replaces, OutboxKind::Send, Some(Hold::Undo(seconds)))
    }

    pub(super) fn send_later(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        at: i64,
        server_hold: bool,
    ) -> Result<(), Error> {
        // A time that has passed is a send now.
        let hold =
            (at > self.shared.clock.now()).then_some(Hold::Until(Schedule { at, server_hold }));
        self.queue_draft(draft, replaces, OutboxKind::Send, hold)
    }

    pub(super) fn save_draft(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
    ) -> Result<(), Error> {
        // The message itself does not say how it is to be delivered.
        let delivery = compose::Delivery {
            dsn: draft.dsn.clone(),
            require_tls: draft.require_tls,
            deliver_by: draft.deliver_by,
        }
        .header()
        .map_err(crate::StorageError::backend)?;
        self.queue_with_header(draft, replaces, OutboxKind::SaveDraft, None, delivery)
    }

    /// Queues `draft` for sending with `header` added to its header fields:
    /// a field the engine itself writes, which a draft's own may not be
    /// (see [`compose::header_refusal`]).
    pub(super) fn send_with_engine_header(
        &self,
        draft: Draft,
        header: DraftHeader,
    ) -> Result<(), Error> {
        self.queue_with_header(draft, None, OutboxKind::Send, None, Some(header))
    }

    fn queue_draft(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        kind: OutboxKind,
        hold: Option<Hold>,
    ) -> Result<(), Error> {
        self.queue_with_header(draft, replaces, kind, hold, None)
    }

    /// The declared size is not authoritative: never render a partial file.
    pub(super) fn staged_bytes(
        &self,
        token: &str,
        size: u64,
    ) -> Result<fluxmail_proto::Bytes, Error> {
        let bytes = self.staged_attachment(token)?;
        if usize::try_from(size).ok() != Some(bytes.len()) {
            return Err(invalid("staged attachment size does not match"));
        }
        Ok(bytes)
    }

    fn queue_with_header(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        kind: OutboxKind,
        hold: Option<Hold>,
        engine_header: Option<DraftHeader>,
    ) -> Result<(), Error> {
        let account = draft.account;
        self.store_draft(draft, replaces, kind, hold, engine_header, None)?;
        announce_queued(&self.shared, account)
    }

    /// Returns the committed item and its lock so the caller can announce it
    /// before a worker claims it, or release the lock and announce a batch.
    fn store_draft(
        &self,
        draft: Draft,
        replaces: Option<MessageId>,
        kind: OutboxKind,
        hold: Option<Hold>,
        engine_header: Option<DraftHeader>,
        check: Option<DraftCheck<'_>>,
    ) -> Result<(OutboxItem, Locked<'_>), Error> {
        let sending = kind == OutboxKind::Send;
        let known = self
            .shared
            .submissions
            .smtp_features(draft.account, self.shared.clock.now());
        let (identity, reply, can_reuse, batch, original_settings, origin) = {
            let mut storage = self.shared.lock()?;
            let account = configured(&*storage, draft.account)?;
            // The settings event can still be on its way to the editor.
            // Check the reviewed destination before reading private content.
            check_mailbox(&account, draft.expected_mailbox.as_deref())?;
            check_available_draft(&*storage, draft.account, replaces)?;
            if sending {
                check_delivery_options(&account, &draft, known)?;
            }
            check_draft_fields(&draft)?;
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
                // A saved answer stays one when the message it answers is
                // not held here.
                let links = match replaces {
                    Some(id) => storage.message_links(id)?,
                    None => None,
                };
                links.and_then(|links| {
                    Some(Reply {
                        message_id: links.in_reply_to.into_iter().next()?,
                        in_reply_to: Vec::new(),
                        references: links.references,
                    })
                })
            };
            if let Some(id) = draft.forward_of
                && storage.message_location(id)?.is_none()
            {
                return Err(Error::MessageNotFound(id));
            }
            let identity = choose_identity(&mut storage, &account, draft.identity)?;
            let origin = if sending
                && draft.invitation.is_some()
                && draft.protection.is_none()
                && draft.reply_to.is_none()
                && !draft.require_tls
            {
                invitation::organizer::revision::route(&account, &identity)
            } else {
                None
            };
            (
                identity,
                reply,
                sending
                    && draft.protection.is_none()
                    && matches!(account.settings, Some(ServerSettings::Imap(_)))
                    && known.is_none_or(|features| features.burl_imap),
                match &check {
                    Some(DraftCheck::Merge { first, mailbox, .. }) => {
                        Some((*first, (*mailbox).to_owned()))
                    }
                    _ => None,
                },
                account.settings,
                origin,
            )
        };

        // Bind the choice to the same owned identity used to build both
        // the envelope and the From header. A local alias can change in
        // place while the editor checks recipients or waits on a draft.
        let check_sender = |expected: Option<&str>| {
            if expected.is_some_and(|address| address != identity.address.as_str()) {
                return Err(sender_changed());
            }
            Ok(())
        };
        check_sender(draft.expected_sender.as_deref())?;
        let automatic = draft.invitation.is_some()
            && draft
                .text
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
            && draft
                .html
                .as_deref()
                .is_none_or(|html| html.trim().is_empty());
        let marker = super::editable::invitation::marker(&draft, automatic);
        let mut attachments = Vec::with_capacity(draft.attachments.len());
        let mut staged = BTreeMap::new();
        let mut sources = Vec::new();
        let mut reuse = compose::Reuse::default();
        for file in draft.attachments {
            let bytes = match file.content {
                AttachmentContent::Bytes(bytes) => bytes,
                AttachmentContent::Staged {
                    token,
                    size,
                    source,
                    expected_sender,
                    copied_from,
                } => {
                    check_sender(expected_sender.as_deref())?;
                    if sending && let Some(source) = source {
                        sources.push(source);
                    }
                    let whole = matches!(copied_from, Some((_, None)));
                    if can_reuse && let Some((message, Some(part))) = copied_from {
                        reuse.pending.insert(attachments.len(), (message, part));
                    }
                    // Only metadata is needed to order the MIME parts.
                    // Resolve the payload at the point of serialization.
                    staged.insert(attachments.len(), (token, size, whole));
                    fluxmail_proto::Bytes::default()
                }
                AttachmentContent::Part { message, part } => {
                    if can_reuse {
                        reuse
                            .pending
                            .insert(attachments.len(), (message, part.clone()));
                    }
                    self.attachment(message, part, None, &Abandon::default())?
                }
                AttachmentContent::Message(message) => self.forwarded_message(message)?,
            };
            attachments.push((file.name, file.mime_type, file.content_id, bytes));
        }
        let date = self.shared.clock.now();
        let from = sender(&identity);
        validate_address(&from.address)?;
        let message_id = compose::new_message_id(&from.address);
        let prepared = match &draft.invitation {
            Some(new) => {
                let organizer = Participant {
                    address: from.address.clone(),
                    name: from.name.clone(),
                    role: ParticipantRole::Chair,
                    status: ParticipationStatus::NeedsAction,
                    rsvp: false,
                };
                Some(
                    invites::prepare(
                        new,
                        &organizer,
                        &draft.subject,
                        || match marker {
                            Some(prefix) => format!("{prefix}{message_id}"),
                            None => compose::new_message_id(&from.address),
                        },
                        date,
                    )
                    .map_err(|reason| invalid(&reason))?,
                )
            }
            None => None,
        };
        for attendee in prepared
            .iter()
            .flat_map(|prepared| &prepared.invitation.attendees)
        {
            validate_address(&attendee.address)?;
        }
        // An invitation without words of its own says what the event is.
        let text = match &prepared {
            Some(prepared) if automatic => Some(prepared.text.clone()),
            _ => draft.text,
        };
        // A draft with only HTML has its words as plain text too: signed
        // without them, the plain text would be the signature alone.
        let text = match (&text, &draft.html) {
            (None, Some(html)) => Some(html_to_text(html).trim_end().to_owned()),
            (Some(given), Some(html)) if given.trim().is_empty() => {
                Some(html_to_text(html).trim_end().to_owned())
            }
            _ => text,
        };
        let outgoing = Outgoing {
            from,
            reply_to: draft.reply_to.or_else(|| {
                identity.reply_to.map(|address| Correspondent {
                    name: None,
                    address: address.into(),
                })
            }),
            to: draft.to,
            cc: draft.cc,
            bcc: draft.bcc,
            subject: draft.subject,
            text: sign_text(text, &identity.signature),
            html: sign_html(
                draft.html,
                &identity.signature,
                identity.signature_html.as_deref(),
            ),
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
            priority: draft.priority,
            sensitivity: draft.sensitivity,
            headers: draft.headers.into_iter().chain(engine_header).collect(),
            calendar: match (&prepared, &draft.invitation) {
                (Some(prepared), Some(new)) => Some(Calendar {
                    method: new.method,
                    ics: prepared.ics.clone(),
                }),
                _ => None,
            },
        };
        let mut envelope = match identity.remote_id.as_deref() {
            Some(remote) => compose::envelope(&outgoing).with_identity(remote),
            None => compose::envelope(&outgoing),
        };
        if sending {
            envelope.dsn = draft.dsn;
            envelope.require_tls = draft.require_tls;
            envelope.deliver_by = draft.deliver_by;
            if envelope.recipients.is_empty() {
                return Err(invalid("a message needs at least one recipient"));
            }
            for recipient in outgoing.to.iter().chain(&outgoing.cc).chain(&outgoing.bcc) {
                validate_address(&recipient.address)?;
            }
        }
        let mut copies = Vec::new();
        let resolve = |index: usize| {
            staged
                .get(&index)
                .map(|(token, size, whole)| {
                    let bytes = self.staged_bytes(token, *size);
                    if *whole {
                        bytes.map(without_blind)
                    } else {
                        bytes
                    }
                })
                .transpose()
        };
        let raw = if sending {
            let rendered = keys::render_copies(
                &self.shared,
                draft.account,
                &outgoing,
                draft.protection,
                &resolve,
                &mut reuse,
            )?;
            envelope.stored_parts = reuse.recorded;
            if !rendered.hidden.is_empty() {
                let account = configured(&*self.shared.lock()?, draft.account)?;
                if !account.settings.as_ref().is_some_and(delivers_copies) {
                    return Err(cannot_hide_recipients());
                }
            }
            envelope.recipients = rendered.main.recipients;
            for copy in rendered.hidden {
                let mut recipients = copy.recipients.into_iter();
                if let Some(last) = recipients.next_back() {
                    copies.extend(recipients.map(|recipient| NewCopy {
                        recipient,
                        raw: copy.raw.clone(),
                    }));
                    copies.push(NewCopy {
                        recipient: last,
                        raw: copy.raw,
                    });
                }
            }
            rendered.main.raw
        } else {
            keys::render_draft(
                &self.shared,
                draft.account,
                &outgoing,
                draft.protection,
                &resolve,
            )?
        };
        // Only a new, authored request or an engine-generated successor
        // can establish who organized a meeting. A user-supplied UID cannot.
        let revision = match &check {
            Some(DraftCheck::Revision(review, stamp)) => Some((*review, *stamp)),
            _ => None,
        };
        let meeting = if sending
            && draft
                .invitation
                .as_ref()
                .is_some_and(|new| new.uid.is_none() || revision.is_some())
            && draft.reply_of.is_none()
            && draft.forward_of.is_none()
            && outgoing.bcc.is_empty()
            && copies.is_empty()
        {
            prepared.as_ref().and_then(|request| {
                invitation::organizer::queued(draft.account, identity.id, request, origin, revision)
            })
        } else {
            None
        };
        let mut reviewed_outbox = None;
        let (item, storage) = store_copies(
            &self.shared,
            NewOutbox {
                compose: draft.compose,
                account: draft.account,
                kind,
                phase: match hold {
                    None => OutboxPhase::Ready,
                    // From now: preparing the message took its time too.
                    Some(Hold::Undo(seconds)) => OutboxPhase::UndoWindow {
                        until: wake_at(
                            self.shared.clock.now(),
                            std::time::Duration::from_secs(u64::from(seconds)),
                        ),
                    },
                    Some(Hold::Until(schedule)) => OutboxPhase::UndoWindow { until: schedule.at },
                },
                schedule: match hold {
                    Some(Hold::Until(schedule)) => Some(schedule),
                    _ => None,
                },
                raw,
                envelope,
                subject: outgoing.subject,
                to: outgoing.to,
                replaces,
                reply_of: draft.reply_of,
                forward_of: draft.forward_of,
                receipt_for: None,
                queued_at: date,
            },
            copies,
            &sources,
            meeting,
            batch.map(|(first, mailbox)| crate::NewMerge {
                first,
                mailbox,
                identity: identity.id,
                sender: identity.address.as_str().to_owned(),
                message_id: outgoing.message_id,
            }),
            |storage| {
                let current = configured(&**storage, draft.account)?;
                check_mailbox(&current, draft.expected_mailbox.as_deref())?;
                if let Some(previous) = &original_settings
                    && super::accounts::destination_changed(previous, &current, kind)
                {
                    return Err(Error::OutgoingServerChanged);
                }
                // Loading files and signing can outlive a change of
                // identity. Check under the lock that covers insertion.
                if (sending || draft.expected_sender.is_some())
                    && storage.identity(identity.id)?.is_none_or(|current| {
                        current.account != draft.account
                            || current.address != identity.address
                            || identity.remote_id.is_some()
                                && current.remote_id != identity.remote_id
                    })
                {
                    return Err(sender_changed());
                }
                match &check {
                    Some(DraftCheck::Reply(expected)) => {
                        if reply_activity::read(&**storage, expected.source)? != **expected {
                            return Err(Error::ReplyActivityChanged);
                        }
                    }
                    Some(DraftCheck::Merge {
                        contacts: Some(contacts),
                        ..
                    }) => {
                        contacts.check(storage)?;
                    }
                    Some(DraftCheck::Revision(expected, _)) => {
                        if meeting.is_none() {
                            return Err(Error::CalendarChanged);
                        }
                        invitation::organizer::revision::check_queue(
                            storage,
                            expected,
                            self.shared.clock.now(),
                        )?;
                    }
                    Some(DraftCheck::Merge { contacts: None, .. }) | None => {}
                }
                // A reviewed send announces a full queue. Do its fallible
                // read before inserting, under the same lock as the checks.
                if matches!(check, Some(DraftCheck::Reply(_) | DraftCheck::Revision(..))) {
                    reviewed_outbox = Some(outbox_items(&**storage)?);
                }
                Ok(None)
            },
        )?;
        if let Some(mut items) = reviewed_outbox {
            let key = (item.queued_at, item.id);
            let at = items.partition_point(|prior| (prior.queued_at, prior.id) < key);
            items.insert(at, item.clone());
            storage.publish(Event::OutboxChanged(items));
        }
        if let Some(DraftCheck::Merge {
            contacts: Some(check),
            ..
        }) = check
        {
            check.queued(&storage);
        }
        Ok((item, storage))
    }

    /// What the server holds of an account whose mailbox is gone.
    pub(super) fn stranded_outgoing(&self, account: AccountId) -> Result<Vec<OutboxItem>, Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        if !self.shared.mailbox_unavailable(account) {
            return Ok(Vec::new());
        }
        Ok(storage
            .outbox(Some(account))?
            .into_iter()
            .filter(is_server_pending)
            .map(|entry| entry.item)
            .collect())
    }

    pub(super) fn cancel_outgoing(&self, id: OutboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        self.cancel_entry(&mut storage, entry)
    }

    /// Claims the local copy under one lock. A send that reached the
    /// server between opening it and asking for it back cannot be claimed.
    pub(super) fn take_back_outgoing(&self, id: OutboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        check_editable(&entry)?;
        finish_cancel(&mut storage, &entry)
    }

    /// A request to edit must survive losing the server's answer, even if
    /// the writer has closed the app by the time it is received.
    pub(super) fn return_held_outgoing(
        &self,
        id: OutboxId,
        account: AccountId,
        compose: ComposeId,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let mut entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        if entry.item.account != account || entry.item.compose != compose {
            return Err(Error::OutboxNotFound(id));
        }
        if made_by_engine(&entry)
            || entry.item.kind != OutboxKind::Send
            || entry.item.accepted
            || entry.item.partial
        {
            return Err(Error::OutboxBusy(id));
        }
        if unconfirmed(&entry) {
            return Err(Error::OutboxUnconfirmed(id));
        }
        let OutboxPhase::ServerPending {
            cancel,
            return_to_editor,
            ..
        } = &mut entry.phase
        else {
            return Err(Error::OutboxBusy(id));
        };
        if *cancel {
            return Err(Error::OutboxBusy(id));
        }
        *cancel = true;
        *return_to_editor = true;
        storage.set_outbox_progress(id, None, Some(&entry.phase))?;
        self.shared.wake_outbox(account);
        announce_outbox(&storage)
    }

    fn cancel_entry(&self, storage: &mut Locked<'_>, entry: OutboxEntry) -> Result<(), Error> {
        let id = entry.item.id;
        if entry.dispatch.is_some()
            && entry.item.accepted
            && entry.item.state == OutboxState::Working
        {
            return Err(Error::OutboxBusy(id));
        }
        let copies =
            |wanted: fn(&CopyState) -> bool| entry.copies.iter().any(|copy| wanted(&copy.state));
        let undecided =
            copies(|state| !matches!(state, CopyState::Delivered | CopyState::Discarded));
        // Some recipients have the message, and the others are given up.
        let partial = entry.item.partial;
        let working = entry.item.state == OutboxState::Working;
        // Someone has the message: only the recipients and copies still to go
        // can be given up, and the worker finishes the rest.
        let finishes = partial
            || entry.item.accepted
                && match entry.phase {
                    OutboxPhase::Filed(_) | OutboxPhase::FiledReplacing(_) => undecided,
                    OutboxPhase::Ready | OutboxPhase::LocalHold { .. } => true,
                    _ => false,
                };
        match cancellation(&entry.phase, working) {
            // The worker would send to the others from the state it read.
            Cancellation::Undo if partial && working => {
                Err(invalid("the outbox entry is being worked on"))
            }
            Cancellation::Irreversible => Err(invalid(
                "the server holds this message and cannot give it back",
            )),
            Cancellation::Busy => Err(invalid("the outbox entry is being worked on")),
            Cancellation::RequestRemote => {
                let mut phase = entry.phase;
                if let OutboxPhase::ServerPending { cancel, .. } = &mut phase {
                    *cancel = true;
                }
                storage.set_outbox_progress(id, None, Some(&phase))?;
                self.shared.wake_outbox(entry.item.account);
                Ok(())
            }
            Cancellation::Undo | Cancellation::Discard if finishes => {
                for copy in &entry.copies {
                    if copy.state != CopyState::Delivered {
                        storage.set_outbox_copy(id, &copy.recipient, &CopyState::Discarded)?;
                    }
                }
                let phase = partial.then(|| settled(&entry.phase));
                storage.set_outbox_progress(id, Some(&OutboxState::Queued), phase.as_ref())?;
                announce_outbox(storage)?;
                self.shared.wake_outbox(entry.item.account);
                Ok(())
            }
            // A copy whose answer was lost may have arrived: the send cannot
            // be called undone.
            Cancellation::Undo if !copies(|state| *state == CopyState::Submitting) => {
                finish_cancel(storage, &entry)
            }
            Cancellation::Undo | Cancellation::Discard => {
                give_up_filing(storage, &entry)?;
                reopen_receipt(storage, &entry)?;
                invitation::organizer::revision::abandon(storage, &entry)?;
                remove_entry(storage, &entry, Removal::Discard)
            }
        }
    }

    /// Lets every send in an undo window on this device go out now.
    pub(super) fn end_undo_windows(&self) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let now = self.shared.clock.now();
        let mut accounts = Vec::new();
        for entry in storage.outbox(None)? {
            if entry.schedule.is_some() {
                continue;
            }
            let phase = match entry.phase {
                OutboxPhase::UndoWindow { until } if until > now => {
                    OutboxPhase::UndoWindow { until: now }
                }
                OutboxPhase::LocalHold { until, limited: 0 } if until > now => {
                    OutboxPhase::LocalHold {
                        until: now,
                        limited: 0,
                    }
                }
                _ => continue,
            };
            storage.set_outbox_progress(entry.item.id, None, Some(&phase))?;
            accounts.push(entry.item.account);
        }
        if accounts.is_empty() {
            return Ok(());
        }
        announce_outbox(&storage)?;
        for account in accounts {
            self.shared.wake_outbox(account);
        }
        Ok(())
    }

    pub(super) fn retry_outgoing(&self, id: OutboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let entry = storage.outbox_entry(id)?.ok_or(Error::OutboxNotFound(id))?;
        deliver::verify_submission(&storage, &entry, self.shared.clock.now())?;
        // The retry gives up the checkpoint that tells so.
        let unanswered = unanswered(&entry);
        let phase = match retry_plan(
            entry.phase,
            entry.schedule.map(|schedule| schedule.at),
            entry.item.kind == OutboxKind::Send,
            matches!(entry.item.state, OutboxState::Failed(_)),
        ) {
            RetryPlan::Reject => {
                return Err(invalid("only a failed outbox entry can be retried"));
            }
            RetryPlan::Requeue => None,
            RetryPlan::Reset(phase) => Some(phase),
        };
        if unanswered {
            storage.set_outbox_uncertain(id)?;
        }
        // Those that arrived are not sent again.
        for copy in &entry.copies {
            if matches!(
                copy.state,
                CopyState::Refused(_) | CopyState::Submitting | CopyState::Held { .. }
            ) {
                storage.set_outbox_copy(id, &copy.recipient, &CopyState::Waiting)?;
            }
        }
        storage.set_outbox_progress(id, Some(&OutboxState::Queued), phase.as_ref())?;
        announce_outbox(&storage)?;
        self.shared.wake_outbox(entry.item.account);
        Ok(())
    }

    pub(super) fn unsubscribe(
        &self,
        message: MessageId,
        approved: Option<UnsubscribeMethod>,
        expected: Option<fluxmail_proto::SubscriptionKey>,
    ) -> Result<(), Error> {
        // An explicit mail confirmation selects that route, not an implicit
        // fallback: re-read its exact fields without depending on DKIM DNS.
        let mail_only = matches!(approved, Some(UnsubscribeMethod::Mailto { .. }));
        let claim = self.claim_subscription(message, expected.as_ref())?;
        let _scope = self.unsubscribe_scope(message)?;
        let way = self.way_out(message, &self.message_source(message)?.raw, mail_only)?;
        if let Some(method) = approved {
            let matches = match (&way, method) {
                (WayOut::OneClick(_), UnsubscribeMethod::OneClick) => true,
                (
                    WayOut::Mail(mail),
                    UnsubscribeMethod::Mailto {
                        address,
                        subject,
                        body,
                        cc,
                    },
                ) => {
                    mail.address == address
                        && mail.subject == subject
                        && mail.body == body
                        && mail.cc == cc
                }
                _ => false,
            };
            if !matches {
                return Err(UnsubscribeError::Changed.into());
            }
        }
        match way {
            WayOut::OneClick(url) => {
                if let Some(group) = expected {
                    self.recheck_subscription(message, group)?;
                }
                if !claim.live() {
                    return Err(UnsubscribeError::Changed.into());
                }
                self.shared.unsubscribe_http.post_one_click(&url)?;
                // A local write failure cannot undo the POST. Reporting a
                // failed request here would invite an accidental resend.
                if let Err(error) = self.record_unsubscribe(message, &claim) {
                    log::warn!("could not save one-click request time: {error}");
                }
                Ok(())
            }
            WayOut::Mail(mail) => self.unsubscribe_by_mail(message, mail),
            WayOut::Page { unsigned: true, .. } => Err(invalid(
                "the one-click unsubscribe request has no verified signature",
            )),
            WayOut::Page { .. } => Err(invalid(
                "the mailing list requires opening its unsubscribe page",
            )),
            WayOut::Nothing => Err(invalid("the message does not offer an unsubscribe method")),
        }
    }

    fn record_unsubscribe(
        &self,
        message: MessageId,
        claim: &super::subscriptions::Claim<'_>,
    ) -> Result<(), Error> {
        let at = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        if claim.live()
            && storage.record_subscription_request(message, &claim.key, &claim.opened, at)?
        {
            storage.publish(Event::UnsubscribeRequested { message, at });
        }
        Ok(())
    }

    /// How [`unsubscribe`](Self::unsubscribe) would leave the message's list.
    pub(super) fn unsubscribe_method(
        &self,
        message: MessageId,
    ) -> Result<UnsubscribeMethod, Error> {
        let _scope = self.unsubscribe_scope(message)?;
        self.review_unsubscribe(message, false)
    }

    fn unsubscribe_scope(&self, message: MessageId) -> Result<Box<dyn std::any::Any>, Error> {
        let account = self
            .shared
            .lock()?
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?
            .account;
        Ok(self.shared.network.enter(account))
    }

    pub(super) fn unsubscribe_mail(&self, message: MessageId) -> Result<UnsubscribeMethod, Error> {
        self.review_unsubscribe(message, true)
    }

    fn review_unsubscribe(
        &self,
        message: MessageId,
        mail_only: bool,
    ) -> Result<UnsubscribeMethod, Error> {
        let source = self.message_source(message)?;
        Ok(match self.way_out(message, &source.raw, mail_only)? {
            WayOut::OneClick(_) => UnsubscribeMethod::OneClick,
            WayOut::Mail(mail) => UnsubscribeMethod::Mailto {
                address: mail.address,
                subject: mail.subject,
                body: mail.body,
                cc: mail.cc,
            },
            WayOut::Page { url, .. } => UnsubscribeMethod::Web { url },
            WayOut::Nothing => UnsubscribeMethod::None,
        })
    }

    /// The way out of the list that the message's headers offer and the
    /// engine can use: a one-click request only when the message's DKIM
    /// signature covers it (which asks DNS), else the list's address, else
    /// its page. A DNS failure that leaves no other way out is an error.
    fn way_out(&self, message: MessageId, raw: &[u8], mail_only: bool) -> Result<WayOut, Error> {
        let Some(unsub) = parse::list_unsubscribe(raw) else {
            return Ok(WayOut::Nothing);
        };
        let allowed = mail_only
            || unsub
                .url
                .as_deref()
                .is_none_or(|url| self.shared.unsubscribe_http.allows_url(url));
        if !allowed && unsub.mailto.is_none() {
            return Err(UnsubscribeError::Blocked.into());
        }
        let url = eligible_list_url(unsub.url, mail_only, allowed);
        let click = unsub.advertised_one_click && url.is_some();
        let verification = if click {
            let receiving = receiving_hosts(&self.message_account(message)?);
            let arrived_at = arrival(&self.shared, message)?;
            self.shared
                .list_verifier
                .permits_one_click(raw, &receiving, arrived_at)
                .map_err(|_| UnsubscribeError::Verification)
        } else {
            Ok(false)
        };
        let mail = if matches!(verification, Ok(true)) {
            None
        } else {
            unsub.mailto.as_deref().and_then(parse::mailto)
        };
        Ok(select_way_out(click, url, mail, verification)?)
    }

    /// Queues the mail that leaves a list, from the identity that received
    /// the message.
    fn unsubscribe_by_mail(&self, message: MessageId, mail: parse::Mailto) -> Result<(), Error> {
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
            cc: mail
                .cc
                .into_iter()
                .map(|address| Correspondent {
                    name: None,
                    address,
                })
                .collect(),
            bcc: Vec::new(),
            subject: mail.subject.unwrap_or_default(),
            text: mail.body,
            html: None,
            files: Vec::new(),
            reply: None,
            date,
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: Vec::new(),
            calendar: None,
        };
        let envelope = compose::envelope(&outgoing);
        let raw = compose::build(&outgoing);
        enqueue(
            &self.shared,
            NewOutbox {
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
                schedule: None,
            },
        )
    }

    /// The account that has the message, and the identity it was written to
    /// as a sender; the default identity when it names none of them.
    fn received_sender(&self, message: MessageId) -> Result<(AccountId, Correspondent), Error> {
        let mut storage = self.shared.lock()?;
        let location = storage
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?;
        let account = configured(&*storage, location.account)?;
        let summary = storage
            .summaries(&[message])?
            .into_iter()
            .next()
            .ok_or(Error::MessageNotFound(message))?;
        let identity = match addressed_identity(&storage, account.id, &summary)? {
            Some(identity) => identity,
            None => choose_identity(&mut storage, &account, None)?,
        };
        let from = sender(&identity);
        validate_address(&from.address)?;
        Ok((account.id, from))
    }
}

/// Gives accounts from databases written before identities a stable default.
pub(super) fn ensure_identity(storage: &mut Locked<'_>, account: &Account) -> Result<(), Error> {
    if storage.identities(Some(account.id))?.is_empty() {
        storage.insert_identity(
            account.id,
            &IdentityFields {
                name: account.display_name.clone(),
                address: account.address.clone(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                signature_position: SignaturePosition::default(),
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
        && !storage.receipt_answered(id)?
        && !storage
            .outbox(Some(location.account))?
            .iter()
            .any(|entry| entry.receipt_for == Some(id)))
}

/// Puts `new` in the outbox and has the account's worker send it. A message
/// that goes out ([`OutboxKind::Send`]) is signed with its sender's DKIM key
/// first, when it has one, and refused when it exceeds the size the account's
/// submission server has announced. Takes the storage lock itself.
pub(super) fn enqueue(shared: &Arc<Shared>, new: NewOutbox) -> Result<(), Error> {
    enqueue_entry(shared, new).map(|_| ())
}

/// [`enqueue`], for a caller that has more to do with the entry.
pub(super) fn enqueue_entry(shared: &Arc<Shared>, new: NewOutbox) -> Result<OutboxId, Error> {
    let account = new.account;
    let (item, _) = store_copies(shared, new, Vec::new(), &[], None, None, |_| Ok(None))?;
    announce_queued(shared, account)?;
    Ok(item.id)
}

/// Tells what the outbox holds now, and has the account's worker see to it.
fn announce_queued(shared: &Arc<Shared>, account: AccountId) -> Result<(), Error> {
    announce_outbox(&shared.lock()?)?;
    shared.wake_outbox(account);
    Ok(())
}

/// The part of [`enqueue_entry`] before [`announce_queued`], with the copies
/// of the recipients the others must not learn of. They are signed and
/// limited in size as the message is. A caller can check that its source
/// is still current after signing and record the result under the same lock.
fn store_copies<'a>(
    shared: &'a Arc<Shared>,
    mut new: NewOutbox,
    mut copies: Vec<NewCopy>,
    sources: &[fluxmail_proto::AttachmentRef],
    meeting: Option<crate::InvitationProof>,
    merge: Option<crate::NewMerge>,
    check: impl FnOnce(&Locked<'_>) -> Result<Option<crate::InvitationDispatch>, Error>,
) -> Result<(OutboxItem, Locked<'a>), Error> {
    let account = new.account;
    // The message is final here, protection included: sign last.
    if new.kind == OutboxKind::Send {
        let unsigned = new.raw.len();
        new.raw = dkim_sign(shared, account, &new.envelope.from, new.raw)?;
        // The signature covers the bytes that are sent: a sent copy built
        // from a server's own bytes of a file might not be them.
        if new.raw.len() != unsigned {
            new.envelope.stored_parts.clear();
        }
        for copy in &mut copies {
            let raw = std::mem::take(&mut copy.raw);
            copy.raw = dkim_sign(shared, account, &new.envelope.from, raw)?;
        }
        // A message the server has said it will not take is refused now,
        // not after a round in the outbox.
        let limit = shared
            .submissions
            .smtp_features(account, shared.clock.now())
            .and_then(|features| features.max_size)
            .or_else(|| shared.submissions.store_features(account)?.max_upload);
        if let Some(limit) = limit {
            let largest = copies
                .iter()
                .map(|copy| copy.raw.len())
                .fold(new.raw.len(), usize::max);
            let size = u64::try_from(largest).unwrap_or(u64::MAX);
            if size > limit {
                return Err(Error::TooLarge { size, limit });
            }
        }
    }
    // As the headers have them. Keys were looked up by the stored spelling.
    let recipients = copies.iter_mut().map(|copy| &mut copy.recipient);
    for address in std::iter::once(&mut new.envelope.from)
        .chain(&mut new.envelope.recipients)
        .chain(recipients)
    {
        *address = compose::wire_address(address).into_owned();
    }
    let mut storage = shared.lock()?;
    let owner = configured(&*storage, account)?;
    if let Some(batch) = &merge
        && driver::jmap::evidence_key(&*storage, &owner)?.as_ref() != Some(&batch.mailbox)
    {
        return Err(Error::OutgoingServerChanged);
    }
    // Another editor may have queued a replacement while this one encoded
    // attachments. Check again under the lock that covers insertion.
    check_available_draft(&*storage, account, new.replaces)?;
    if let Some(id) = new.receipt_for
        && !receipt_pending(&*storage, id)?
    {
        return Err(invalid("a read receipt has already been queued or sent"));
    }
    let receipt_for = new.receipt_for;
    let dispatch = check(&storage)?;
    let supersedes = match &dispatch {
        Some(reply) => reply.replacement(&storage, account)?,
        None => None,
    };
    let entry = storage.enqueue_recorded(new, copies, dispatch, supersedes, meeting, merge)?;
    // Link under the same lock as enqueue: even a worker already draining
    // this account cannot claim the message before the links are recorded.
    if !sources.is_empty()
        && storage
            .track_attachment_send(entry.item.id, sources)
            .is_err()
    {
        log::warn!("could not link outgoing attachments to recent use");
    }
    // At once: the message may have moved, or have another id, by the time
    // the receipt is out.
    if let Some(id) = receipt_for {
        storage.set_receipt_answered(id, true)?;
    }
    Ok((entry.item, storage))
}

/// Whether the server holds the entry's message and says what becomes of it.
pub(super) fn is_server_pending(entry: &OutboxEntry) -> bool {
    matches!(entry.phase, OutboxPhase::ServerPending { .. })
}

pub(super) fn announce_outbox(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::OutboxChanged(outbox_items(&**storage)?));
    Ok(())
}

/// Leaves the message that was to be filed once `entry` is sent where it is:
/// the entry is given up.
fn give_up_filing(storage: &mut Locked<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    if let Some(filing) = entry.filing {
        ops::forget_filings(&mut **storage, entry.item.account, &[filing.message])?;
    }
    Ok(())
}

/// Queues again what a refused login stopped after the server had taken the
/// message, once the account has new credentials. Nobody is sent it twice:
/// only recipients still to go, and the sent copy, are left. A message nobody
/// has got waits for the person, who may have sent it some other way.
pub(super) fn resume_accepted(storage: &mut Locked<'_>, account: AccountId) -> Result<(), Error> {
    let mut resumed = false;
    for entry in storage.outbox(Some(account))? {
        if entry.item.accepted
            && matches!(&entry.item.state, OutboxState::Failed(failure)
                if failure.kind == FailureKind::Unauthenticated)
        {
            storage.set_outbox_state(entry.item.id, &OutboxState::Queued)?;
            resumed = true;
        }
    }
    if resumed {
        announce_outbox(storage)?;
    }
    Ok(())
}

/// Names the lost answers that earlier versions stored as a
/// [`Conflict`](FailureKind::Conflict): the message may have been sent. Such
/// an entry is not tried again by itself, so nothing else corrects it.
pub(super) fn name_lost_answers(storage: &mut Locked<'_>) -> Result<(), Error> {
    for entry in storage.outbox(None)? {
        if let OutboxState::Failed(failure) = &entry.item.state
            && failure.kind == FailureKind::Conflict
            && answer_lost(&entry)
        {
            let mut failure = failure.clone();
            failure.kind = FailureKind::Unconfirmed;
            storage.set_outbox_state(entry.item.id, &OutboxState::Failed(failure))?;
        }
    }
    Ok(())
}

/// Lets a message ask for its receipt again whose `entry` is given up,
/// unless the receipt may have reached the sender.
fn reopen_receipt(storage: &mut Locked<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    let may_have_left = entry.uncertain
        || entry.item.accepted
        || matches!(
            entry.phase,
            OutboxPhase::Submitting
                | OutboxPhase::Staged {
                    submitting: true,
                    ..
                }
        );
    if let Some(id) = entry.receipt_for
        && !may_have_left
    {
        storage.set_receipt_answered(id, false)?;
    }
    Ok(())
}

/// Removes an entry whose last attempt reached nobody. It is announced as
/// taken back unless an earlier one may have reached someone.
fn finish_cancel(storage: &mut Locked<'_>, entry: &OutboxEntry) -> Result<(), Error> {
    give_up_filing(storage, entry)?;
    reopen_receipt(storage, entry)?;
    invitation::organizer::revision::abandon(storage, entry)?;
    remove_entry(storage, entry, Removal::Cancel)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Removal {
    Sent,
    Discard,
    Cancel,
}

fn remove_entry(
    storage: &mut Locked<'_>,
    entry: &OutboxEntry,
    reason: Removal,
) -> Result<(), Error> {
    let id = entry.item.id;
    // While a draft can still be taken back, do the fallible read before
    // deleting the writer's only copy.
    let snapshot = if reason == Removal::Cancel {
        let mut items = outbox_items(&**storage)?;
        items.retain(|item| item.id != id);
        Some(items)
    } else {
        None
    };
    let undone = reason == Removal::Cancel && !entry.uncertain;
    let status = match reason {
        Removal::Sent => fluxmail_proto::MergeStatus::Sent,
        Removal::Cancel if !entry.uncertain => fluxmail_proto::MergeStatus::Canceled,
        // Giving up the Sent copy cannot undo server acceptance. A lost
        // submission answer alone remains inconclusive.
        Removal::Discard if entry.delivered || entry.item.accepted => {
            fluxmail_proto::MergeStatus::Sent
        }
        Removal::Cancel | Removal::Discard => fluxmail_proto::MergeStatus::Unknown,
    };
    if !storage.finish_outbox(id, status)? {
        return Ok(());
    }
    if let Some(items) = snapshot {
        storage.publish(Event::OutboxChanged(items));
    } else {
        announce_outbox(storage)?;
    }
    if undone {
        storage.publish(Event::OutgoingCanceled {
            id,
            account: entry.item.account,
        });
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

pub(super) fn choose_identity(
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

/// The identity of `account` that one of the message's recipients is: what
/// answers the message goes out as the address it was written to.
pub(super) fn addressed_identity(
    storage: &Locked<'_>,
    account: AccountId,
    summary: &MessageSummary,
) -> Result<Option<Identity>, Error> {
    let identities = storage.identities(Some(account))?;
    Ok(summary
        .to
        .iter()
        .chain(&summary.cc)
        .find_map(|recipient| {
            identities.iter().find(|identity| {
                compose::same_address(identity.address.as_str(), &recipient.address)
            })
        })
        .cloned())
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
    fields.signature_html = fields
        .signature_html
        .take()
        .filter(|html| !html.trim().is_empty());
    if let Some(html) = &fields.signature_html {
        // The plain-text part of a message carries what the HTML shows.
        fields.signature = html_to_text(html).trim().to_owned();
    }
    Ok(fields)
}

/// The mailbox copy stays in place until its replacement succeeds. Sending
/// or editing that older copy in the meantime would create a second queue
/// entry. A returned send still owns its draft until taken back or deleted.
pub(super) fn check_available_draft(
    storage: &dyn Storage,
    account: AccountId,
    replaces: Option<MessageId>,
) -> Result<(), Error> {
    check_replacement(storage, account, replaces)?;
    if let Some(id) = replaces
        && storage
            .outbox(Some(account))?
            .iter()
            .any(|entry| entry.replaces == Some(id))
    {
        return Err(Error::MessageBusy(id));
    }
    Ok(())
}

/// The replacement itself may still be taken back for editing.
pub(super) fn check_replacement(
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

pub(super) fn configured(storage: &dyn Storage, id: AccountId) -> Result<Account, Error> {
    let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
    if account.settings.is_none() {
        return Err(Error::AccountNotConfigured(id));
    }
    Ok(account)
}

pub(super) fn sender(identity: &Identity) -> Correspondent {
    Correspondent {
        name: (!identity.name.is_empty()).then(|| identity.name.clone()),
        address: identity.address.as_str().to_owned(),
    }
}

pub(crate) fn validate_address(address: &str) -> Result<(), Error> {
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

/// The signature of a plain-text message: below a `-- ` line. The lines of
/// the signature lose their trailing blanks: the flowed text a draft is
/// saved as cannot carry them, and a signature that reads back differently
/// would be added a second time. `None` for an identity without one.
pub(super) fn text_signature(signature: &str) -> Option<String> {
    if signature.is_empty() {
        return None;
    }
    let lines: Vec<&str> = signature.lines().map(str::trim_end).collect();
    Some(format!("-- \n{}", lines.join("\n")))
}

/// The signature of an HTML message; `None` for an identity without one.
pub(super) fn html_signature(signature: &str, signature_html: Option<&str>) -> Option<String> {
    if let Some(markup) = signature_html {
        return Some(format!("<div>-- <br>{markup}</div>"));
    }
    if signature.is_empty() {
        return None;
    }
    let mut block = String::from("<p>-- <br>");
    for ch in signature.chars() {
        match ch {
            '&' => block.push_str("&amp;"),
            '<' => block.push_str("&lt;"),
            '>' => block.push_str("&gt;"),
            '\n' => block.push_str("<br>"),
            '\r' => {}
            _ => block.push(ch),
        }
    }
    block.push_str("</p>");
    Some(block)
}

/// `text` with the signature at its end, below a `-- ` line, unless the
/// text carries the signature already: a draft is signed when saved, and
/// signed again when it is sent. A draft that quotes a message
/// ([`Query::QuotedDraft`](fluxmail_proto::Query::QuotedDraft)) carries it
/// where the identity's [`SignaturePosition`] puts it, above the quote
/// perhaps, so the signature is looked for anywhere.
fn sign_text(text: Option<String>, signature: &str) -> Option<String> {
    let Some(block) = text_signature(signature) else {
        return text;
    };
    let mut text = text.unwrap_or_default();
    if text.contains(&block) {
        return Some(text);
    }
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(&block);
    Some(text)
}

/// [`sign_text`] for the HTML body.
fn sign_html(
    html: Option<String>,
    signature: &str,
    signature_html: Option<&str>,
) -> Option<String> {
    let mut html = html?;
    let Some(block) = html_signature(signature, signature_html) else {
        return Some(html);
    };
    if !html.contains(&block) {
        html.push_str(&block);
    }
    Some(html)
}

fn invalid(message: &str) -> Error {
    Error::OutgoingInvalid(message.to_owned())
}

fn check_mailbox(account: &Account, expected: Option<&str>) -> Result<(), Error> {
    if expected.is_some_and(|selected| selected != account.mailbox_fingerprint()) {
        return Err(Error::OutgoingServerChanged);
    }
    Ok(())
}

fn sender_changed() -> Error {
    invalid("the confirmed sender has changed. Edit the message and choose a sender before sending")
}

/// Refuses a draft, before anything is queued, that asks for what its
/// account's way of sending cannot carry: Gmail's API and Microsoft Graph
/// take no delivery status notifications, and only SMTP submission takes
/// REQUIRETLS. A JMAP server may or may not offer DSN; the submission
/// says. An SMTP server says what it offers when a session opens: when the
/// engine has seen that (`known`), what it lacks is refused here too.
fn check_delivery_options(
    account: &Account,
    draft: &Draft,
    known: Option<SubmissionFeatures>,
) -> Result<(), Error> {
    let Some(settings) = &account.settings else {
        return Ok(());
    };
    if let Some(by) = draft.deliver_by
        && !(1..=DeliverBy::MAX_SECONDS).contains(&by.seconds)
    {
        return Err(invalid(
            "the delivery deadline must be between 1 and 999999999 seconds",
        ));
    }
    if settings.smtp().is_some() {
        let Some(features) = known else {
            return Ok(());
        };
        if let Some(by) = draft.deliver_by {
            let refusal = match features.deliver_by {
                None => Some("the mail server does not offer DELIVERBY".to_owned()),
                Some(minimum) if by.mode == DeliverByMode::Return && by.seconds < minimum => {
                    Some(format!(
                        "the mail server returns an undelivered message only after {minimum} seconds or more"
                    ))
                }
                Some(_) => None,
            };
            if let Some(message) = refusal {
                return Err(Error::Remote(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    message,
                )));
            }
        }
        let lacking = if draft.require_tls && !features.require_tls {
            "REQUIRETLS"
        } else if draft.dsn.is_some() && !features.dsn {
            "DSN"
        } else {
            return Ok(());
        };
        return Err(Error::Remote(RemoteError::new(
            RemoteErrorKind::Unsupported,
            format!("the mail server does not offer {lacking}"),
        )));
    }
    let (name, dsn_possible) = match settings {
        ServerSettings::Gmail(_) => ("Gmail", false),
        ServerSettings::Graph(_) => ("Microsoft Graph", false),
        _ => ("JMAP", true),
    };
    let unsupported = if draft.require_tls {
        "REQUIRETLS"
    } else if draft.deliver_by.is_some() {
        "DELIVERBY"
    } else if draft.dsn.is_some() && !dsn_possible {
        "delivery status notifications"
    } else {
        return Ok(());
    };
    Err(Error::Remote(RemoteError::new(
        RemoteErrorKind::Unsupported,
        format!("sending through {name} cannot ask for {unsupported}"),
    )))
}

/// Refuses a draft whose own header fields or `Reply-To` cannot go into a
/// message, before anything is queued.
fn check_draft_fields(draft: &Draft) -> Result<(), Error> {
    for header in &draft.headers {
        if let Some(reason) = compose::header_refusal(header) {
            return Err(Error::OutgoingInvalid(reason));
        }
    }
    if let Some(reply_to) = &draft.reply_to {
        validate_address(&reply_to.address)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
