//! Composition commands and typed query results. The engine owns messages and delivery state.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use fluxmail_proto::{
    AccountId, Command, ComposeId, Draft, Identity, IdentityId, OutboxId, Query, QuoteRequest,
    Response,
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
    /// The account defaults offered for a new message, in account order.
    pub(crate) async fn compose_senders(self) -> Result<Vec<ComposeSender>, Message> {
        let identities = self.compose_identities().await?;
        Ok(self.accounts.with(|accounts| {
            accounts
                .iter()
                .filter(|account| account.settings.is_some())
                .filter_map(|account| {
                    let identity = identities
                        .iter()
                        .find(|identity| identity.account == account.id && identity.is_default)?;
                    Some(ComposeSender {
                        account: account.id,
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
        let Response::QuotedDraft(draft) = self.request(Query::QuotedDraft { request }).await?
        else {
            return Err(Message::Internal("expected a quoted draft".to_owned()));
        };
        let identity = self
            .compose_identities()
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

    async fn compose_identities(self) -> Result<Vec<Identity>, Message> {
        match self.request(Query::Identities).await? {
            Response::Identities(identities) => Ok(identities),
            _ => Err(Message::Internal("expected sending identities".to_owned())),
        }
    }

    /// Queues a send or a draft save. Acceptance means the work is in the outbox.
    pub(crate) async fn queue_composition(self, draft: Draft, send: bool) -> Result<(), Message> {
        self.remember_recipients(&draft.to);
        self.remember_recipients(&draft.cc);
        self.remember_recipients(&draft.bcc);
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

    /// Queues a send held for `seconds` so it can be canceled with
    /// [`Self::cancel_outgoing`].
    pub(crate) async fn send_with_undo(self, draft: Draft, seconds: u32) -> Result<(), Message> {
        self.remember_recipients(&draft.to);
        self.remember_recipients(&draft.cc);
        self.remember_recipients(&draft.bcc);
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
