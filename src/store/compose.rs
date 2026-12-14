//! Composition commands and typed query results. The engine owns messages and delivery state.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use fluxmail_proto::{
    AccountId, Command, ComposeId, Draft, IdentityId, OutboxId, Query, QuoteRequest, Response,
    Template, TemplateDraft, TemplateId, TemplateRequest,
};
use nsh_core::prelude::SharedString;

use super::{Message, Store};

static NEXT_COMPOSE: AtomicU64 = AtomicU64::new(1);

/// Allocates a distinct id for each compose session in this app.
pub(crate) fn next_compose_id() -> ComposeId {
    ComposeId(NEXT_COMPOSE.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, PartialEq)]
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

    /// Queues a send or a draft save. Acceptance means the work is in the outbox.
    pub(crate) async fn queue_composition(self, draft: Draft, send: bool) -> Result<(), Message> {
        self.send(if send {
            Command::SendMessage {
                draft,
                replaces: None,
            }
        } else {
            Command::SaveDraft {
                draft,
                replaces: None,
            }
        })
        .await
    }

    /// Queue for the requested local instant, retaining the ability to cancel.
    pub(crate) async fn schedule_send(self, draft: Draft, at: i64) -> Result<(), Message> {
        self.send(Command::SendLater {
            draft,
            replaces: None,
            at,
            server_hold: false,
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
