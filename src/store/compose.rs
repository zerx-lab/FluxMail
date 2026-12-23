//! Composition commands and typed query results. The engine owns messages and delivery state.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use fluxmail_proto::{
    AccountId, Command, ComposeId, DiscoveredKey, Draft, EmailAddress, EncryptionRecommendation,
    Event, IdentityId, KeyInfo, MailboxRole, MergeRequest, MessageId, OutboxId, OutboxItem,
    OutboxKind, Query, QuoteRequest, Response, ServerSettings, SubmissionCapabilities, Template,
    TemplateDraft, TemplateId, TemplateRequest,
};
use jiff::SignedDuration;
use nsh_core::prelude::SharedString;

use super::{Message, Store};

static NEXT_COMPOSE: AtomicU64 = AtomicU64::new(1);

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

/// The draft a compose session left in the mailbox.
#[derive(Debug, Default)]
pub(super) struct SessionDraft {
    saved: Option<MessageId>,
    /// The message itself was queued: no draft of it is to stay.
    sent: bool,
}

pub(super) type SessionDrafts = HashMap<ComposeId, SessionDraft>;

/// What to do with a finished composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    SaveDraft,
    Send,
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
    pub(crate) identity: IdentityId,
    pub(crate) address: SharedString,
}

impl Store {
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
                            identity: identity.id,
                            address: Arc::<str>::from(identity.address.as_str()).into(),
                        })
                })
                .collect()
        }))
    }

    /// Builds a quote and resolves the exact sender, which may be an alias.
    pub(crate) async fn prepare_quote(
        self,
        request: QuoteRequest,
    ) -> Result<(Draft, ComposeSender), Message> {
        let draft = self.quoted_draft(request).await?;
        let identity = self
            .identities()
            .await?
            .into_iter()
            .find(|identity| draft.identity == Some(identity.id))
            .ok_or(Message::NotFound)?;
        let sender = ComposeSender {
            account: draft.account,
            identity: identity.id,
            address: Arc::<str>::from(identity.address.as_str()).into(),
        };
        Ok((draft, sender))
    }

    pub(crate) async fn quoted_draft(self, request: QuoteRequest) -> Result<Draft, Message> {
        match self.request(Query::QuotedDraft { request }).await? {
            Response::QuotedDraft(draft) => Ok(draft),
            _ => Err(Message::Internal("expected a quoted draft".to_owned())),
        }
    }

    /// Queues a composition in place of the draft its session saved before.
    /// Acceptance means the work is in the outbox.
    pub(crate) async fn queue_composition(
        self,
        mut draft: Draft,
        submission: Submission,
        sender: &ComposeSender,
    ) -> Result<(), Message> {
        // One constraint binds the whole submission, including delayed sends.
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
                .await
                .filter(|account| *account == draft.account)
                .map(|_| id),
            None => None,
        };
        self.send(match submission {
            Submission::SaveDraft => Command::SaveDraft { draft, replaces },
            Submission::Send => Command::SendMessage { draft, replaces },
            Submission::Later { at, server_hold } => Command::SendLater {
                draft,
                replaces,
                at,
                server_hold,
            },
        })
        .await?;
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

    /// Takes back the draft saves of `compose` that have not reached the
    /// mailbox, and waits for one already on its way. Returns whether any was
    /// taken back, so what it held is saved nowhere.
    pub(crate) async fn withdraw_draft_saves(self, compose: ComposeId) -> bool {
        let (changed, changes) = async_channel::bounded(1);
        let subscription = self.subscribe_events(move |event| {
            if matches!(event, Event::OutboxChanged(_)) {
                // Full means a change is already waiting to be looked at.
                changed.try_send(()).ok();
            }
        });
        let mut withdrawn = false;
        while let Ok(outbox) = self.current_outbox().await {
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
            draft.saved.replace(message).filter(|last| *last != message)
        });
        if let Some(id) = left {
            self.discard_draft(id);
        }
    }

    pub(super) fn drafts_removed(self, ids: &[MessageId]) {
        self.session_drafts.with(|drafts| {
            for draft in drafts.values_mut() {
                if draft.saved.is_some_and(|saved| ids.contains(&saved)) {
                    draft.saved = None;
                }
            }
        });
    }

    /// The account that holds `id`, while it is still a draft: one moved
    /// elsewhere is no longer the composer's to remove.
    async fn draft_account(self, id: MessageId) -> Option<AccountId> {
        let summary = self.message_summary(id).await.ok()?;
        let draft = summary.flags.draft
            || self.mailboxes.with_untracked(|mailboxes| {
                mailboxes.iter().any(|mailbox| {
                    mailbox.id == summary.mailbox && mailbox.role == MailboxRole::Drafts
                })
            });
        draft.then_some(summary.account)
    }

    fn discard_draft(self, id: MessageId) {
        self.run_operation(async move {
            if self.draft_account(id).await.is_none() {
                return;
            }
            if let Err(error) = self.delete_message(id, true).await {
                self.report("notifications.draft_left", error);
            }
        });
    }

    /// Whether the message was encrypted. One that cannot be read counts as
    /// encrypted.
    pub(crate) async fn message_was_encrypted(self, id: MessageId) -> bool {
        match self.request(Query::MessageBody { id }).await {
            Ok(Response::MessageBody(body)) => {
                body.security.is_some_and(|security| security.encrypted)
            }
            _ => true,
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

    /// Queues one message per row. A failure may leave the rows before the
    /// refused one queued.
    pub(crate) async fn send_merge(self, request: MergeRequest) -> Result<(), Message> {
        self.send(Command::SendMerge { request }).await
    }

    /// The outbox as the engine has it now, ahead of events still arriving.
    pub(crate) async fn current_outbox(self) -> Result<Vec<OutboxItem>, Message> {
        match self.request(Query::Outbox).await? {
            Response::Outbox(items) => Ok(items),
            _ => Err(Message::Internal("expected the outbox".to_owned())),
        }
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
    pub(crate) async fn send_with_undo(self, draft: Draft, seconds: u32) -> Result<(), Message> {
        self.send(Command::SendWithUndo {
            draft,
            replaces: None,
            seconds,
        })
        .await
    }

    pub(crate) async fn retry_outgoing(self, id: OutboxId) -> Result<(), Message> {
        self.send(Command::RetryOutgoing { id }).await
    }

    pub(crate) async fn cancel_outgoing(self, id: OutboxId) -> Result<(), Message> {
        self.send(Command::CancelOutgoing { id }).await
    }
}
