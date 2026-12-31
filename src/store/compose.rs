//! Composition commands and typed query results. The engine owns messages and delivery state.

mod merge;

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use fluxmail_proto::{
    AccountId, Command, ComposeId, DiscoveredKey, Draft, DraftSource, EditableDraft, EmailAddress,
    EncryptionRecommendation, Event, IdentityId, KeyInfo, Mailbox, MailboxRole, MergeRequest,
    MessageId, OutboxId, OutboxItem, OutboxKind, OutboxState, Query, QuoteRequest, QuotedBody,
    Response, ScheduledSend, ServerSettings, SubmissionCapabilities, Template, TemplateDraft,
    TemplateId, TemplateRequest,
};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use nsh_core::prelude::{SharedString, timer};

use super::{
    Message, RecipientPolicy, Store,
    gmail::{Either, race},
};

static NEXT_COMPOSE: AtomicU64 = AtomicU64::new(1);

/// How long a message sent from the composer is held for its Undo: as long
/// as the notice that offers it shows.
const UNDO_SECONDS: u32 = 8;

const TOO_LATE: Message = Message::Label("compose.outbox.too_late");

/// The outbox keeps the copy for manual recovery after this window closes.
const RETURN_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UndoSend {
    /// The original composer may be reopened.
    TakenBack,
    /// The server refused or hasn't answered. The outbox owns the only copy.
    InOutbox,
}

/// Allocates a distinct id for each compose session in this app.
pub(crate) fn next_compose_id() -> ComposeId {
    reserve_compose_ids(1)
}

/// Allocates `count` consecutive ids and returns the first: a mail merge
/// numbers its messages from the one it is given.
///
/// The outbox keeps the ids of its entries across launches. Counting from the
/// clock keeps clear of those before the outbox is read, and
/// [`pass_compose_ids`] does once it is, should the clock have been set back.
pub(crate) fn reserve_compose_ids(count: u64) -> ComposeId {
    let clock = SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0)
        .ok()
        .and_then(|age| u64::try_from(age.as_micros()).ok())
        .unwrap_or(0);
    NEXT_COMPOSE.fetch_max(clock, Ordering::Relaxed);
    ComposeId(NEXT_COMPOSE.fetch_add(count, Ordering::Relaxed))
}

/// Keeps ids allocated from now on clear of the ones `items` hold.
pub(super) fn pass_compose_ids(items: &[OutboxItem]) {
    if let Some(last) = items.iter().map(|item| item.compose.0).max() {
        NEXT_COMPOSE.fetch_max(last.saturating_add(1), Ordering::Relaxed);
    }
}

/// How far local time was from UTC at `date` (Unix seconds), in minutes: a
/// quote dates its original as the reader does, daylight saving included.
pub(crate) fn quote_offset_minutes(date: i64) -> i32 {
    offset_minutes_in(&crate::ui::local_zone(), date)
}

pub(super) fn offset_minutes_in(zone: &TimeZone, date: i64) -> i32 {
    Timestamp::from_second(date).map_or(0, |at| zone.to_offset(at).seconds() / 60)
}

/// The draft a compose session left in the mailbox.
#[derive(Debug, Default)]
pub(super) struct SessionDraft {
    saved: Option<MessageId>,
    /// An explicit adoption (including detaching from a mailbox) starts
    /// a different chain. Removing the old message during a save does not.
    adoption: u64,
    confirmed: bool,
    /// The message itself was queued: no draft of it is to stay.
    sent: bool,
    /// The time the message being edited was scheduled for.
    schedule: Option<ScheduledSend>,
}

pub(super) type SessionDrafts = HashMap<ComposeId, SessionDraft>;

/// Identifies a saved draft in this window without retaining mail headers.
#[derive(Clone, Copy)]
pub(crate) struct DraftStamp {
    compose: ComposeId,
    adoption: u64,
    message: MessageId,
    confirmed: bool,
}

impl DraftStamp {
    /// Only the worker's DraftSaved can vouch for a replacement message.
    pub(crate) fn follows(self, first: Self) -> bool {
        self.compose == first.compose
            && self.adoption == first.adoption
            && (self.message == first.message || self.confirmed)
    }
}

/// What to do with a finished composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    SaveDraft,
    Send,
    /// Held for a moment, so that [`Store::undo_send`] can take it back.
    SendWithUndo,
    /// For the requested instant. With `server_hold` a server that cannot
    /// give the message back may hold it too, which ends the ability to
    /// cancel it.
    Later {
        at: i64,
        server_hold: bool,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ComposeSender {
    pub(crate) account: AccountId,
    /// Local to this session. A delegated mailbox may change without a
    /// change to either the identity id or its address, even on a switch back.
    pub(crate) mailbox: u64,
    pub(crate) identity: IdentityId,
    pub(crate) address: SharedString,
}

impl Store {
    pub(super) fn retire_senders(self, account: AccountId) {
        self.primary_mailboxes.update(|known| {
            known.remove(&account);
        });
        self.sender_epochs.update(|epochs| {
            let epoch = epochs.entry(account).or_default();
            *epoch = epoch.wrapping_add(1);
        });
        self.retire_invitation_calendar(account);
        self.retire_claims(account);
    }

    pub(crate) fn sender_epoch(self, account: AccountId) -> u64 {
        self.sender_epochs
            .with(|epochs| epochs.get(&account).copied().unwrap_or_default())
    }

    pub(crate) fn sender_current(self, sender: &ComposeSender) -> bool {
        self.sender_epoch(sender.account) == sender.mailbox
            && self.accounts.with(|accounts| {
                accounts
                    .iter()
                    .any(|a| a.id == sender.account && a.settings.is_some())
            })
    }

    /// Capture the approved destination for the engine's final check. UI
    /// generations alone cannot see a switch whose event is still in flight.
    pub(crate) fn sender_fingerprint(self, sender: &ComposeSender) -> Result<String, Message> {
        if self.sender_epoch(sender.account) == sender.mailbox
            && let Some(mailbox) = self.accounts.with_untracked(|accounts| {
                accounts
                    .iter()
                    .find(|a| a.id == sender.account && a.settings.is_some())
                    .map(fluxmail_proto::Account::mailbox_fingerprint)
            })
        {
            return Ok(mailbox);
        }
        Err(Message::Label("compose.mailbox.changed"))
    }

    /// Configured accounts in account order, with each account's default first.
    pub(crate) async fn compose_senders(self) -> Result<Vec<ComposeSender>, Message> {
        let mut identities = self.identities().await?;
        identities.sort_by_key(|identity| !identity.is_default);
        Ok(self.accounts.with(|accounts| {
            accounts
                .iter()
                .filter(|account| account.settings.is_some())
                .flat_map(|account| {
                    identities
                        .iter()
                        .filter(move |identity| identity.account == account.id)
                        .map(|identity| ComposeSender {
                            account: identity.account,
                            mailbox: self.sender_epoch(identity.account),
                            identity: identity.id,
                            address: Arc::<str>::from(identity.address.as_str()).into(),
                        })
                })
                .collect()
        }))
    }

    /// A quote with a historical From but no matching identity must wait
    /// for the writer to choose. Older backends can omit both fields.
    pub(crate) fn quote_needs_sender(draft: &Draft) -> bool {
        draft.identity.is_none() && draft.expected_sender.is_some()
    }

    /// The account owning a message is only known after reading it. Keep
    /// the sparse set of changed generations for this read, not the whole
    /// account list. Even an A → B → A switch invalidates an earlier read.
    pub(crate) fn draft_read(self) -> impl Fn(&Draft) -> Result<(), Message> {
        let epochs = self.sender_epochs.get_untracked();
        move |draft| {
            let epoch = epochs.get(&draft.account).copied().unwrap_or_default();
            if self.sender_epoch(draft.account) != epoch
                || draft.expected_mailbox.as_ref().is_some_and(|expected| {
                    !self.accounts.with_untracked(|accounts| {
                        accounts.iter().any(|account| {
                            account.id == draft.account
                                && account.mailbox_fingerprint() == *expected
                        })
                    })
                })
            {
                return Err(Message::Label("compose.mailbox.source_changed"));
            }
            Ok(())
        }
    }

    /// Quick replies have no sender or recipient picker. The last value is
    /// the quote without its signature, for a reply moved into the composer.
    pub(crate) async fn prepare_quote(
        self,
        request: QuoteRequest,
    ) -> Result<(Draft, ComposeSender, Option<QuotedBody>), Message> {
        let current = self.draft_read();
        let (draft, unsigned) = self.quoted_draft(request).await?;
        current(&draft)?;
        if Self::quote_needs_sender(&draft) {
            return Err(Message::Label("compose.quote.open_editor"));
        }
        let (mut draft, sender) = self.resolve_quote(draft).await?;
        current(&draft)?;
        // A quick reply can go directly to SendWithUndo.
        draft.expected_mailbox = Some(self.sender_fingerprint(&sender)?);
        Ok((draft, sender, unsigned))
    }

    /// Resolves the exact sender, which may be an alias.
    pub(crate) async fn resolve_quote(
        self,
        mut draft: Draft,
    ) -> Result<(Draft, ComposeSender), Message> {
        let mailbox = self.sender_epoch(draft.account);
        let identity = self
            .identities()
            .await?
            .into_iter()
            .find(|identity| {
                draft.account == identity.account && draft.identity == Some(identity.id)
            })
            .ok_or(Message::NotFound)?;
        // Quick replies can go straight to SendWithUndo. A full composer
        // updates this again if the writer picks another identity.
        if draft
            .expected_sender
            .as_deref()
            .is_some_and(|selected| selected != identity.address.as_str())
        {
            return Err(Message::Label("compose.files.sender_missing"));
        }
        draft.expected_sender = Some(identity.address.to_string());
        let sender = ComposeSender {
            account: draft.account,
            mailbox,
            identity: identity.id,
            address: Arc::<str>::from(identity.address.as_str()).into(),
        };
        Ok((draft, sender))
    }

    /// The quoted draft, and its quote without the signature when it holds
    /// one.
    pub(crate) async fn quoted_draft(
        self,
        request: QuoteRequest,
    ) -> Result<(Draft, Option<QuotedBody>), Message> {
        match self.request(Query::QuotedDraft { request }).await? {
            Response::QuotedDraft { draft, unsigned } => Ok((draft, unsigned)),
            _ => Err(Message::Internal("expected a quoted draft".to_owned())),
        }
    }

    /// The saved message can be the only local record of the parent header.
    pub(crate) fn reply_source(
        self,
        compose: ComposeId,
        original: Option<MessageId>,
    ) -> Option<fluxmail_proto::ReplySource> {
        original
            .map(fluxmail_proto::ReplySource::Original)
            .or_else(|| {
                let _ = self.draft_revision.get();
                self.session_drafts
                    .with(|drafts| drafts.get(&compose).and_then(|draft| draft.saved))
                    .map(fluxmail_proto::ReplySource::SavedDraft)
            })
    }

    pub(crate) fn draft_stamp(
        self,
        compose: ComposeId,
        source: fluxmail_proto::ReplySource,
    ) -> Option<DraftStamp> {
        let fluxmail_proto::ReplySource::SavedDraft(message) = source else {
            return None;
        };
        self.session_drafts.with(|drafts| {
            let draft = drafts.get(&compose)?;
            (!draft.sent && draft.saved == Some(message)).then_some(DraftStamp {
                compose,
                adoption: draft.adoption,
                message,
                confirmed: draft.confirmed,
            })
        })
    }

    /// Only headers on this device, including direct replies in Sent.
    pub(crate) async fn reply_activity(
        self,
        source: fluxmail_proto::ReplySource,
    ) -> Result<fluxmail_proto::ReplyActivity, Message> {
        match self.request(Query::ReplyActivity { source }).await? {
            Response::ReplyActivity(review) if review.source == source => Ok(review),
            _ => Err(Message::MailOperation),
        }
    }

    /// A local Sent folder can exist before its headers finish syncing.
    /// Both the composer and a notification must treat that gap as unknown.
    pub(crate) fn can_compare_replies(self, activity: &fluxmail_proto::ReplyActivity) -> bool {
        activity.comparable
            && activity.history_gap.is_none()
            && self
                .account_sync(activity.account)
                .is_some_and(|sync| sync.state == fluxmail_proto::SyncState::Idle)
    }

    /// Subscribers see the previous folder and outbox lists here. Only
    /// compare Sent coverage on the original's account, not the sender chosen
    /// for this reply. A first sync can finish without changing any counts.
    pub(crate) fn reply_history_changed(self, event: &Event, owner: Option<AccountId>) -> bool {
        let watches = |id| owner.is_none_or(|account| account == id);
        match event {
            Event::OutboxChanged(items) => {
                // Another sender can queue a reply to this exact original.
                // Recheck membership, never display the other account's data.
                // Progress updates and autosaved drafts need no header read.
                let active = |item: &OutboxItem| {
                    (item.kind == OutboxKind::Send && item.state != OutboxState::Returned)
                        .then_some(item.id)
                };
                self.outbox.with_untracked(|known| {
                    known
                        .iter()
                        .filter_map(active)
                        .ne(items.iter().filter_map(active))
                })
            }
            Event::SyncStateChanged(sync) => {
                watches(sync.account) && sync.state == fluxmail_proto::SyncState::Idle
            }
            Event::AccountRemoved { id } => watches(*id),
            Event::MailboxesChanged { account, mailboxes } if watches(*account) => {
                let coverage = |folders: &[Mailbox]| {
                    let mut sent = folders
                        .iter()
                        .filter(|m| m.account == *account && m.role == MailboxRole::Sent)
                        .map(|m| {
                            let readable =
                                m.selectable && m.rights.is_none_or(|rights| rights.read);
                            (m.id, readable, m.has_older, m.total)
                        })
                        .collect::<Vec<_>>();
                    sent.sort_unstable();
                    sent
                };
                self.mailboxes
                    .with_untracked(|known| coverage(known) != coverage(mailboxes))
            }
            _ => false,
        }
    }

    /// Queues a composition in place of the draft its session saved before.
    /// Acceptance means the work is in the outbox.
    pub(crate) async fn queue_composition(
        self,
        mut draft: Draft,
        submission: Submission,
        sender: &ComposeSender,
        reviewed: Option<&RecipientPolicy>,
        activity: Option<fluxmail_proto::ReplyActivity>,
    ) -> Result<(), Message> {
        draft.expected_sender = Some(sender.address.to_string());
        // Older engines also check the address on files from the mailbox.
        for file in &mut draft.attachments {
            if let fluxmail_proto::AttachmentContent::Staged {
                source: Some(_),
                expected_sender,
                ..
            } = &mut file.content
            {
                *expected_sender = Some(sender.address.to_string());
                break;
            }
        }
        let compose = draft.compose;
        let saved = self
            .session_drafts
            .with(|drafts| drafts.get(&compose).and_then(|draft| draft.saved));
        let replaces = match saved {
            Some(id) => self
                .draft_account(id)
                .await?
                .filter(|account| *account == draft.account)
                .map(|_| id),
            None => None,
        };
        // Looking up the saved draft can yield. Check the actual mailbox and
        // the reviewed domain list at the last point before submitting.
        if sender.account != draft.account {
            return Err(Message::Label("compose.mailbox.changed"));
        }
        draft.expected_mailbox = Some(self.sender_fingerprint(sender)?);
        if submission != Submission::SaveDraft {
            self.check_recipient_policy(
                draft.account,
                reviewed.ok_or(Message::Label("office.domains.changed"))?,
            )?;
        }
        let checked = activity.is_some();
        let command = if let Some(reviewed) = activity {
            let timing = match submission {
                Submission::Send => fluxmail_proto::ReplyTiming::Now,
                Submission::SendWithUndo => fluxmail_proto::ReplyTiming::WithUndo {
                    seconds: UNDO_SECONDS,
                },
                Submission::Later { at, server_hold } => {
                    fluxmail_proto::ReplyTiming::Later { at, server_hold }
                }
                Submission::SaveDraft => return Err(Message::MailOperation),
            };
            Command::SendReviewedReply {
                draft,
                replaces,
                timing,
                reviewed: Box::new(reviewed),
            }
        } else {
            match submission {
                Submission::SaveDraft => Command::SaveDraft { draft, replaces },
                Submission::Send => Command::SendMessage { draft, replaces },
                Submission::SendWithUndo => Command::SendWithUndo {
                    draft,
                    replaces,
                    seconds: UNDO_SECONDS,
                },
                Submission::Later { at, server_hold } => Command::SendLater {
                    draft,
                    replaces,
                    at,
                    server_hold,
                },
            }
        };
        self.send(command).await.map_err(|error| match error {
            Message::Conflict if checked => Message::Label("compose.replies.changed"),
            Message::Conflict if replaces.is_some() => Message::Label("compose.edit.busy"),
            other => other,
        })?;
        if submission != Submission::SaveDraft {
            let left = self.session_drafts.with(|drafts| {
                let draft = drafts.entry(compose).or_default();
                draft.sent = true;
                draft.saved
            });
            // Saved in another account, or while this was being queued: the
            // engine does not know to remove it.
            if let Some(id) = left.filter(|id| Some(*id) != replaces) {
                self.discard_draft(id);
            }
        }
        Ok(())
    }

    /// Takes a message written here apart so that it can be edited again.
    pub(crate) async fn editable_draft(
        self,
        source: DraftSource,
    ) -> Result<EditableDraft, Message> {
        let query = Query::EditableDraft {
            source,
            compose: next_compose_id(),
        };
        match self.request(query).await {
            Ok(Response::EditableDraft(draft)) => Ok(*draft),
            Ok(_) => Err(Message::Internal("expected an editable draft".to_owned())),
            Err(error) => Err(match (source, error) {
                (DraftSource::Outbox(_), Message::Conflict) => TOO_LATE,
                (DraftSource::Outbox(id), error) => self.outbox_refused(id, error),
                (DraftSource::Message(_), Message::NotFound) => Message::Label("compose.edit.gone"),
                (DraftSource::Message(_), Message::Conflict) => Message::Label("compose.edit.busy"),
                (DraftSource::Message(_), error) => error,
            }),
        }
    }

    /// Keeps the time the message that `compose` was made to edit was
    /// scheduled for, until its composer asks.
    pub(crate) fn keep_edited_schedule(self, compose: ComposeId, schedule: Option<ScheduledSend>) {
        if schedule.is_some() {
            self.session_drafts
                .with(|drafts| drafts.entry(compose).or_default().schedule = schedule);
        }
    }

    pub(crate) fn edited_schedule(self, compose: ComposeId) -> Option<ScheduledSend> {
        self.session_drafts
            .with(|drafts| drafts.get(&compose).and_then(|draft| draft.schedule))
    }

    /// Makes `draft` the one that `compose` replaces when it saves or sends.
    pub(crate) fn adopt_draft(self, compose: ComposeId, draft: Option<MessageId>) {
        self.session_drafts.with(|drafts| {
            let entry = drafts.entry(compose).or_default();
            entry.saved = draft;
            entry.adoption = entry.adoption.wrapping_add(1);
            entry.confirmed = false;
        });
        self.draft_revision.update(|n| *n = n.wrapping_add(1));
    }

    pub(crate) fn edits_draft(self, compose: ComposeId, id: MessageId) -> bool {
        self.session_drafts.with(|drafts| {
            drafts
                .get(&compose)
                .is_some_and(|draft| !draft.sent && draft.saved == Some(id))
        })
    }

    /// Lets `next` go on with the draft that `sent`, taken back, had saved.
    pub(crate) fn pass_draft_on(self, sent: ComposeId, next: ComposeId) {
        let saved = self
            .session_drafts
            .with(|drafts| drafts.get(&sent).and_then(|draft| draft.saved));
        self.adopt_draft(next, saved);
    }

    /// Restores only the message this editor sent. A server may have taken
    /// it between reading the outbox and attempting the local claim.
    pub(crate) async fn undo_send(
        self,
        account: AccountId,
        compose: ComposeId,
    ) -> Result<UndoSend, Message> {
        let mut matching = self.current_outbox().await?.into_iter().filter(|item| {
            item.account == account && item.compose == compose && item.kind == OutboxKind::Send
        });
        let item = matching.next().ok_or(TOO_LATE)?;
        if matching.next().is_some() || item.accepted || item.partial || item.scheduled.is_some() {
            return Err(TOO_LATE);
        }
        if item.state == OutboxState::Returned
            || item.undo.is_some_and(|undo| undo.cancellation_requested)
        {
            return Ok(UndoSend::InOutbox);
        }
        if item.undo.is_none_or(|undo| !undo.on_server) {
            match self.take_back_outgoing(item.id).await {
                Ok(()) => return Ok(UndoSend::TakenBack),
                Err(error) if error == TOO_LATE => {}
                Err(error) => return Err(error),
            }
        }
        self.return_held_send(item).await
    }

    /// The engine checks and removes the local entry under one lock. A
    /// server-held message cannot be claimed, even if editing began locally.
    pub(crate) async fn take_back_outgoing(self, id: OutboxId) -> Result<(), Message> {
        self.send(Command::TakeBackOutgoing { id })
            .await
            .map_err(|error| self.take_back_refused(id, error))
    }

    fn take_back_refused(self, id: OutboxId, error: Message) -> Message {
        match self.outbox_refused(id, error) {
            Message::Invalid(_) | Message::Conflict => TOO_LATE,
            error => error,
        }
    }

    async fn return_held_send(self, item: OutboxItem) -> Result<UndoSend, Message> {
        let OutboxItem {
            id,
            account,
            compose,
            subject,
            ..
        } = item;
        let (reply, incoming) = async_channel::bounded(1);
        let requested = Cell::new(false);
        let subscription = self.subscribe_events(move |event| {
            let answer = match event {
                Event::MessageSent {
                    id: sent,
                    account: owner,
                } if (*sent, *owner) == (id, account) => {
                    Err(Message::Label("compose.undo.delivered"))
                }
                Event::OutgoingCanceled {
                    id: gone,
                    account: owner,
                } if (*gone, *owner) == (id, account) => {
                    // Someone else claimed or discarded it.
                    Err(Message::Label("compose.outbox.gone"))
                }
                Event::AccountRemoved { id: gone } if *gone == account => Err(Message::NotFound),
                Event::OutboxChanged(items) => {
                    let Some(item) = items.iter().find(|item| {
                        item.id == id
                            && item.account == account
                            && item.compose == compose
                            && item.kind == OutboxKind::Send
                    }) else {
                        // A disappearance alone says nothing about delivery.
                        return;
                    };
                    if item.accepted || item.partial {
                        Err(TOO_LATE)
                    } else if item.state == OutboxState::Returned {
                        Ok(UndoSend::TakenBack)
                    } else if item.undo.is_some_and(|undo| undo.cancellation_requested) {
                        requested.set(true);
                        return;
                    } else if requested.get() && matches!(item.state, OutboxState::Failed(_)) {
                        // The outbox displays the refusal or uncertain outcome.
                        Ok(UndoSend::InOutbox)
                    } else {
                        return;
                    }
                }
                _ => return,
            };
            reply.try_send(answer).ok();
        });
        let answer = async {
            self.send(Command::ReturnHeldOutgoing {
                id,
                account,
                compose,
            })
            .await
            .map_err(|error| self.take_back_refused(id, error))?;
            incoming.recv().await.map_err(|_| Message::NotReady)?
        };
        let result = race(answer, timer(RETURN_WAIT)).await;
        self.unsubscribe_event(subscription);
        match result {
            Either::First(Ok(UndoSend::TakenBack)) => {
                // A second window may already have claimed it. Only the
                // successful claimant may restore a second, editable copy.
                self.take_back_outgoing(id).await?;
                Ok(UndoSend::TakenBack)
            }
            Either::First(other) => other,
            Either::Second(()) => {
                self.notifications.push_outbox(
                    id,
                    "compose.undo.pending",
                    (!subject.trim().is_empty()).then(|| subject.into()),
                    Message::Label("compose.undo.pending_hint"),
                );
                Ok(UndoSend::InOutbox)
            }
        }
    }

    /// Takes back the draft saves of `compose` that have not reached the
    /// mailbox, and waits for one already on its way. Returns whether any was
    /// taken back, so what it held is saved nowhere.
    pub(crate) async fn withdraw_draft_saves(
        self,
        compose: ComposeId,
        sender: &ComposeSender,
    ) -> bool {
        let (changed, changes) = async_channel::bounded(1);
        let account = sender.account;
        let subscription = self.subscribe_events(move |event| {
            if matches!(event, Event::OutboxChanged(_))
                || matches!(event, Event::AccountRemoved { id } if *id == account)
                || matches!(event, Event::AccountUpdated(a) | Event::AccountAdded(a) if a.id == account)
            {
                // Full means a change is already waiting to be looked at.
                changed.try_send(()).ok();
            }
        });
        let mut withdrawn = false;
        while let Ok(outbox) = self.current_outbox().await {
            if !self.sender_current(sender) {
                break;
            }
            let Some(save) = outbox
                .iter()
                .find(|item| item.compose == compose && item.kind == OutboxKind::SaveDraft)
            else {
                break;
            };
            if self.cancel_outgoing(save.id).await.is_ok() {
                withdrawn = true;
            } else if changes.recv().await.is_err() {
                break;
            }
        }
        self.unsubscribe_event(subscription);
        withdrawn
    }

    /// Follows a draft save that reached the mailbox as `message`.
    pub(super) fn draft_saved(self, compose: ComposeId, message: MessageId) {
        let left = self.session_drafts.with(|drafts| {
            let draft = drafts.entry(compose).or_default();
            if draft.sent {
                return Some(message);
            }
            draft.confirmed = true;
            draft.saved.replace(message).filter(|last| *last != message)
        });
        self.draft_revision.update(|n| *n = n.wrapping_add(1));
        if let Some(id) = left {
            self.discard_draft(id);
        }
    }

    pub(super) fn drafts_removed(self, ids: &[MessageId]) {
        let changed = self.session_drafts.with(|drafts| {
            let mut changed = false;
            for draft in drafts.values_mut() {
                if draft.saved.is_some_and(|saved| ids.contains(&saved)) {
                    draft.saved = None;
                    draft.confirmed = false;
                    changed = true;
                }
            }
            changed
        });
        if changed {
            self.draft_revision.update(|n| *n = n.wrapping_add(1));
        }
    }

    /// The account that holds `id`, while it is still a draft: one moved
    /// elsewhere is no longer the composer's to remove.
    async fn draft_account(self, id: MessageId) -> Result<Option<AccountId>, Message> {
        // Losing contact with storage is not evidence that the original is
        // gone. Sending without its ID would bypass the duplicate check.
        let summary = match self.message_summary(id).await {
            Ok(summary) => summary,
            Err(Message::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let draft = summary.flags.draft
            || self.mailboxes.with_untracked(|mailboxes| {
                mailboxes.iter().any(|mailbox| {
                    mailbox.id == summary.mailbox && mailbox.role == MailboxRole::Drafts
                })
            });
        Ok(draft.then_some(summary.account))
    }

    fn discard_draft(self, id: MessageId) {
        self.run_operation(async move {
            match self.draft_account(id).await {
                Ok(Some(_)) => {}
                Ok(None) => return,
                Err(error) => {
                    self.report("notifications.draft_left", error);
                    return;
                }
            }
            if let Err(error) = self.delete_message(id, true).await {
                self.report("notifications.draft_left", error);
            }
        });
    }

    /// Whether the message was encrypted; `None` for one that cannot be read.
    pub(crate) async fn message_was_encrypted(self, id: MessageId) -> Option<bool> {
        match self.request(Query::MessageBody { id }).await {
            Ok(Response::MessageBody(body)) => {
                Some(body.security.is_some_and(|security| security.encrypted))
            }
            _ => None,
        }
    }

    /// The keys and certificates held here, to tell who a draft can be
    /// encrypted to.
    pub(crate) async fn compose_keys(self) -> Result<Vec<KeyInfo>, Message> {
        match self.request(Query::Keys).await? {
            Response::Keys(keys) => Ok(keys),
            _ => Err(Message::Internal("expected the held keys".to_owned())),
        }
    }

    pub(crate) async fn encryption_recommendation(
        self,
        account: AccountId,
        recipients: Vec<EmailAddress>,
        reply_to: Option<MessageId>,
    ) -> Result<EncryptionRecommendation, Message> {
        match self
            .request(Query::EncryptionRecommendation {
                account,
                recipients,
                reply_to,
            })
            .await?
        {
            Response::EncryptionRecommendation(advice) => Ok(advice),
            _ => Err(Message::Internal(
                "expected an encryption recommendation".to_owned(),
            )),
        }
    }

    pub(crate) async fn submission_capabilities(
        self,
        account: AccountId,
    ) -> Result<SubmissionCapabilities, Message> {
        match self
            .request(Query::SubmissionCapabilities { account })
            .await?
        {
            Response::SubmissionCapabilities(capabilities) => Ok(capabilities),
            _ => Err(Message::Internal(
                "expected submission capabilities".to_owned(),
            )),
        }
    }

    /// Whether the account sends through an SMTP server, which tells what it
    /// offers only once a session has opened.
    pub(crate) fn sends_by_smtp(self, account: AccountId) -> bool {
        self.sending_settings(account, |settings| settings.smtp().is_some())
    }

    /// Whether the account's server gives a scheduled message back when asked,
    /// so holding it there costs nothing and needs no choice.
    pub(crate) fn server_returns_held_mail(self, account: AccountId) -> bool {
        self.sending_settings(account, |settings| {
            matches!(settings, ServerSettings::Jmap(_))
        })
    }

    fn sending_settings(
        self,
        account: AccountId,
        test: impl FnOnce(&ServerSettings) -> bool,
    ) -> bool {
        self.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|entry| entry.id == account)
                .and_then(|entry| entry.settings.as_ref())
                .is_some_and(test)
        })
    }

    /// Looks a recipient up in the directories and keyservers that publish
    /// OpenPGP keys. Nothing is kept.
    pub(crate) async fn published_recipient_keys(
        self,
        address: EmailAddress,
    ) -> Result<Vec<DiscoveredKey>, Message> {
        match self.request(Query::DiscoverKeys { address }).await? {
            Response::DiscoveredKeys(keys) => Ok(keys),
            _ => Err(Message::Internal("expected published keys".to_owned())),
        }
    }

    /// Keeps one of the keys [`Self::published_recipient_keys`] found.
    pub(crate) async fn keep_recipient_key(
        self,
        address: EmailAddress,
        fingerprint: String,
    ) -> Result<(), Message> {
        self.send(Command::ImportDiscoveredKey {
            address,
            fingerprint,
        })
        .await
    }

    pub(crate) async fn contact_merge_review(
        self,
        source: fluxmail_proto::ContactMergeSource,
    ) -> Result<fluxmail_proto::ContactMergeReview, Message> {
        match self.request(Query::ContactMergeReview { source }).await? {
            Response::ContactMergeReview(review)
                if !review.version.0.is_empty()
                    && review.people.len() <= fluxmail_proto::ContactMergeReview::MAX_ROWS =>
            {
                Ok(review)
            }
            _ => Err(Message::Internal("expected a contact merge review".into())),
        }
    }

    /// Queues one message per row. Only after `submitting` can a failure
    /// leave some messages in the outbox. Preflight checks never queue any.
    pub(crate) async fn send_merge(
        self,
        mut request: MergeRequest,
        reviewed: &RecipientPolicy,
        selection: Option<fluxmail_proto::ContactMergeSelection>,
        sender: &ComposeSender,
        submitting: impl FnOnce(),
    ) -> Result<merge::Submission, Message> {
        let senders = self.compose_senders().await?;
        request.expected_mailbox = Some(self.sender_fingerprint(sender)?);
        if sender.account != request.account
            || Some(sender.identity) != request.identity
            || Some(sender.address.as_str()) != request.expected_sender.as_deref()
            || !senders.contains(sender)
        {
            return Err(Message::Label("compose.merge.retry_sender.unavailable"));
        }
        self.check_recipient_policy(request.account, reviewed)?;
        if self.backend.get().is_none() {
            return Err(Message::NotReady);
        }
        submitting();
        Ok(self.queue_merge(request, selection).await)
    }

    /// The outbox as the engine has it now, ahead of events still arriving.
    pub(crate) async fn current_outbox(self) -> Result<Vec<OutboxItem>, Message> {
        match self.request(Query::Outbox).await? {
            Response::Outbox(items) => Ok(items),
            _ => Err(Message::Internal("expected the outbox".to_owned())),
        }
    }

    pub(crate) async fn merge_history(
        self,
        sender: &ComposeSender,
        before: Option<OutboxId>,
    ) -> Result<Option<fluxmail_proto::MergeHistory>, Message> {
        let mailbox = self.sender_fingerprint(sender)?;
        let result = self
            .request(Query::MergeHistory {
                account: sender.account,
                before,
            })
            .await?;
        if self.sender_fingerprint(sender)? != mailbox {
            return Err(Message::Label("compose.mailbox.changed"));
        }
        match result {
            Response::MergeHistory(history) => Ok(history),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn confirm_merge(
        self,
        sender: &ComposeSender,
        row: &fluxmail_proto::MergeDelivery,
    ) -> Result<(), Message> {
        self.sender_fingerprint(sender)?;
        self.send(Command::ConfirmMergeDelivery {
            account: sender.account,
            id: row.id,
            previous: row.confirmed_at,
            confirmed: row.confirmed_at.is_none(),
        })
        .await
    }

    pub(crate) async fn templates(self) -> Result<Vec<Template>, Message> {
        match self.request(Query::Templates).await? {
            Response::Templates(templates) => Ok(templates),
            _ => Err(Message::Internal("expected message templates".to_owned())),
        }
    }

    pub(crate) async fn template_draft(self, request: TemplateRequest) -> Result<Draft, Message> {
        match self.request(Query::TemplateDraft { request }).await? {
            Response::TemplateDraft(draft) => Ok(draft),
            _ => Err(Message::Internal(
                "expected a draft from the template".to_owned(),
            )),
        }
    }

    pub(crate) async fn save_template(
        self,
        id: Option<TemplateId>,
        name: String,
        draft: TemplateDraft,
    ) -> Result<(), Message> {
        self.send(match id {
            Some(id) => Command::UpdateTemplate { id, name, draft },
            None => Command::AddTemplate { name, draft },
        })
        .await
    }

    pub(crate) async fn remove_template(self, id: TemplateId) -> Result<(), Message> {
        self.send(Command::RemoveTemplate { id }).await
    }

    /// Queues a send held for `seconds` so it can be canceled with
    /// [`Self::cancel_outgoing`].
    pub(crate) async fn send_reviewed_reply(
        self,
        draft: Draft,
        seconds: u32,
        reviewed: fluxmail_proto::ReplyActivity,
    ) -> Result<(), Message> {
        self.send(Command::SendReviewedReply {
            draft,
            replaces: None,
            timing: fluxmail_proto::ReplyTiming::WithUndo { seconds },
            reviewed: Box::new(reviewed),
        })
        .await
        .map_err(|error| match error {
            Message::Conflict => Message::Label("compose.replies.changed"),
            other => other,
        })
    }

    /// Sends now what this device still holds for its undo window.
    pub(crate) async fn end_undo_windows(self) -> Result<(), Message> {
        self.send(Command::EndUndoWindows).await
    }

    pub(crate) async fn retry_outgoing(self, id: OutboxId) -> Result<(), Message> {
        self.send(Command::RetryOutgoing { id })
            .await
            .map_err(|error| self.outbox_refused(id, error))
    }

    /// Shared by the task panel and both views of an invitation. A reply
    /// accepted by the server may still be waiting to file its sent copy.
    pub(crate) fn can_cancel_outgoing(item: &OutboxItem) -> bool {
        if item.invitation_reply.is_some()
            && (item.accepted || matches!(item.state, OutboxState::Working))
        {
            return false;
        }
        if let Some(scheduled) = item.scheduled {
            return scheduled.cancelable && !scheduled.cancellation_requested;
        }
        if let Some(undo) = item.undo {
            return !undo.cancellation_requested;
        }
        !matches!(item.state, OutboxState::Working)
    }

    pub(crate) async fn cancel_outgoing(self, id: OutboxId) -> Result<(), Message> {
        self.send(Command::CancelOutgoing { id })
            .await
            .map_err(|error| self.outbox_refused(id, error))
    }

    /// Why a command on the outbox entry `id` was refused. The shared text
    /// for a missing thing speaks of accounts. An entry that is gone did not
    /// fail either: its failure must not stand before this answer.
    fn outbox_refused(self, id: OutboxId, error: Message) -> Message {
        match error {
            Message::NotFound => {
                self.notifications.clear_outbox(|gone| gone == id);
                Message::Label("compose.outbox.gone")
            }
            error => error,
        }
    }
}

#[test]
fn only_a_save_in_the_same_editor_can_confirm_a_new_draft_id() {
    let old = DraftStamp {
        compose: ComposeId(1),
        adoption: 1,
        message: MessageId::new(6),
        confirmed: false,
    };
    let other = DraftStamp {
        message: MessageId::new(7),
        ..old
    };
    let saved = DraftStamp {
        confirmed: true,
        ..other
    };
    assert!(old.follows(old));
    assert!(!other.follows(old));
    assert!(saved.follows(old));
    assert!(
        !DraftStamp {
            compose: ComposeId(2),
            ..saved
        }
        .follows(old)
    );
    assert!(
        !DraftStamp {
            adoption: 2,
            ..saved
        }
        .follows(old)
    );
}
