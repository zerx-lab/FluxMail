//! Settings for sending identities. The initial query seeds the list;
//! subsequent changes come from the engine's account-scoped snapshots.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, Command, Event, Identity, IdentityFields, IdentityId, Query, Response,
};
use nsh_core::prelude::*;

use super::{Message, Store};

#[derive(Clone, PartialEq)]
pub(crate) enum IdentityLoad {
    Loading,
    Ready(Vec<Rc<Identity>>),
    Failed(Message),
}

#[derive(Clone, Copy)]
pub(crate) struct IdentityList {
    store: Store,
    account: AccountId,
    snapshot: Signal<IdentityLoad>,
}

impl IdentityList {
    /// Watches one account for the lifetime of the calling settings panel.
    pub(crate) fn watch(store: Store, account: AccountId) -> Self {
        let snapshot = signal(IdentityLoad::Loading);
        let subscription = store.subscribe_events(move |event| {
            if let Event::IdentitiesChanged {
                account: changed,
                identities,
            } = event
                && *changed == account
            {
                snapshot.set(IdentityLoad::Ready(
                    identities.iter().cloned().map(Rc::new).collect(),
                ));
            }
        });
        cleanup(move || store.unsubscribe_event(subscription));
        let list = Self {
            store,
            account,
            snapshot,
        };
        list.reload();
        list
    }

    /// Asks again. The store runs it: the button that asks for it goes away
    /// with the failure it stands under.
    pub(crate) fn reload(self) {
        self.snapshot.set(IdentityLoad::Loading);
        self.store.run_operation(async move {
            let result = self.store.identities().await;
            // A snapshot event can arrive while the initial query is in flight,
            // and the panel can close.
            if self.snapshot.try_get() == Some(IdentityLoad::Loading) {
                self.snapshot.set(match result {
                    Ok(identities) => IdentityLoad::Ready(
                        identities
                            .into_iter()
                            .filter(|identity| identity.account == self.account)
                            .map(Rc::new)
                            .collect(),
                    ),
                    Err(message) => IdentityLoad::Failed(message),
                });
            }
        });
    }

    pub(crate) fn read<T>(self, f: impl FnOnce(&IdentityLoad) -> T) -> T {
        self.snapshot.with(f)
    }
}

impl Store {
    pub(crate) async fn identities(self) -> Result<Vec<Identity>, Message> {
        match self.request(Query::Identities).await? {
            Response::Identities(identities) => Ok(identities),
            _ => Err(Message::Internal("expected sending identities".to_owned())),
        }
    }

    pub(crate) async fn save_identity(
        self,
        account: AccountId,
        id: Option<IdentityId>,
        fields: IdentityFields,
    ) -> Result<(), Message> {
        let command = match id {
            Some(id) => Command::UpdateIdentity { id, fields },
            None => Command::AddIdentity { account, fields },
        };
        self.send(command).await
    }

    pub(crate) async fn remove_identity(self, id: IdentityId) -> Result<(), Message> {
        self.send(Command::RemoveIdentity { id }).await
    }
}
