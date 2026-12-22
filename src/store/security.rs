//! What the security settings read and change besides keys: S/MIME trust,
//! directories, revocation lookups and remote content rules. A [`Feed`]
//! seeds a list with one query; the engine's snapshot events replace it.

use fluxmail_proto::{
    CertificateInfo, Command, Directory, DirectoryEntry, DirectoryId, Event, NewDirectory, Query,
    RemoteContentRule, Response, RevocationPolicy, SmimeTrust,
};
use nsh_core::prelude::*;

use super::{Message, Store};

#[derive(Clone, PartialEq)]
pub(crate) enum Snapshot<T> {
    Loading,
    Ready(T),
    Failed(Message),
}

/// One engine-owned value, current for the lifetime of the panel that
/// watches it.
pub(crate) struct Feed<T: 'static> {
    store: Store,
    owner: Owner,
    query: fn() -> Query,
    read: fn(Response) -> Option<T>,
    snapshot: Signal<Snapshot<T>>,
}

impl<T: 'static> Clone for Feed<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> Copy for Feed<T> {}

impl<T: Clone + PartialEq + 'static> Feed<T> {
    /// `changed` takes the value out of the event that announces it.
    pub(super) fn watch(
        store: Store,
        query: fn() -> Query,
        read: fn(Response) -> Option<T>,
        changed: fn(&Event) -> Option<T>,
    ) -> Self {
        let snapshot = signal(Snapshot::Loading);
        let subscription = store.subscribe_events(move |event| {
            if let Some(value) = changed(event) {
                snapshot.set(Snapshot::Ready(value));
            }
        });
        cleanup(move || store.unsubscribe_event(subscription));
        let feed = Self {
            store,
            owner: Owner::current(),
            query,
            read,
            snapshot,
        };
        feed.reload();
        feed
    }

    /// Runs under the watching panel: the Retry button that asks for it goes
    /// away as soon as the feed is loading again.
    pub(crate) fn reload(self) {
        self.snapshot.set(Snapshot::Loading);
        self.owner.run(|| {
            spawn(async move {
                let result = match self.store.request((self.query)()).await {
                    Ok(response) => (self.read)(response).ok_or_else(|| {
                        Message::Internal("the engine answered with another response".to_owned())
                    }),
                    Err(message) => Err(message),
                };
                // An event that arrived meanwhile is newer than the answer.
                if self
                    .snapshot
                    .with_untracked(|state| matches!(state, Snapshot::Loading))
                {
                    self.snapshot.set(match result {
                        Ok(value) => Snapshot::Ready(value),
                        Err(message) => Snapshot::Failed(message),
                    });
                }
            });
        });
    }

    /// Reads the value once it is here (tracked).
    pub(crate) fn ready<R>(self, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.snapshot.with(|state| match state {
            Snapshot::Ready(value) => Some(f(value)),
            _ => None,
        })
    }

    pub(crate) fn loading(self) -> bool {
        self.snapshot
            .with(|state| matches!(state, Snapshot::Loading))
    }

    pub(crate) fn failure(self) -> Option<Message> {
        self.snapshot.with(|state| match state {
            Snapshot::Failed(message) => Some(message.clone()),
            _ => None,
        })
    }
}

impl Store {
    pub(crate) fn watch_smime_trust(self) -> Feed<SmimeTrust> {
        Feed::watch(
            self,
            || Query::SmimeTrust,
            |response| match response {
                Response::SmimeTrust(trust) => Some(trust),
                _ => None,
            },
            |event| match event {
                Event::SmimeTrustChanged(trust) => Some(trust.clone()),
                _ => None,
            },
        )
    }

    pub(crate) fn watch_directories(self) -> Feed<Vec<Directory>> {
        Feed::watch(
            self,
            || Query::Directories,
            |response| match response {
                Response::Directories(directories) => Some(directories),
                _ => None,
            },
            |event| match event {
                Event::DirectoriesChanged(directories) => Some(directories.clone()),
                _ => None,
            },
        )
    }

    pub(crate) fn watch_revocation(self) -> Feed<RevocationPolicy> {
        Feed::watch(
            self,
            || Query::NetworkSettings,
            |response| match response {
                Response::NetworkSettings(settings) => Some(settings.revocation),
                _ => None,
            },
            |event| match event {
                Event::NetworkSettingsChanged(settings) => Some(settings.revocation),
                _ => None,
            },
        )
    }

    pub(crate) fn watch_remote_rules(self) -> Feed<Vec<RemoteContentRule>> {
        Feed::watch(
            self,
            || Query::RemoteContentRules,
            |response| match response {
                Response::RemoteContentRules(rules) => Some(rules),
                _ => None,
            },
            |event| match event {
                Event::RemoteContentRulesChanged(rules) => Some(rules.clone()),
                _ => None,
            },
        )
    }

    pub(crate) async fn revoke_remote_content(
        self,
        rule: RemoteContentRule,
    ) -> Result<(), Message> {
        self.send(Command::RevokeRemoteContent { rule }).await
    }

    pub(crate) async fn set_revocation_policy(
        self,
        policy: RevocationPolicy,
    ) -> Result<(), Message> {
        self.send(Command::SetRevocationPolicy { policy }).await
    }

    /// The authorities in `pem`, for a person to judge before
    /// [`Self::add_smime_authority`].
    pub(crate) fn read_smime_authorities(self, pem: &str) -> Result<Vec<CertificateInfo>, Message> {
        match crate::backend::read_smime_authorities(pem) {
            Ok(authorities) if !authorities.is_empty() => Ok(authorities),
            Ok(_) => Err(Message::Label("security.authorities.unreadable")),
            Err(error) => {
                log::info!("an S/MIME authority cannot be added: {error}");
                Err(Message::Label("security.authorities.unreadable"))
            }
        }
    }

    pub(crate) async fn add_smime_authority(self, pem: String) -> Result<(), Message> {
        self.send(Command::AddSmimeAuthority { pem }).await
    }

    pub(crate) async fn remove_smime_authority(self, sha256: String) -> Result<(), Message> {
        self.send(Command::RemoveSmimeAuthority { sha256 }).await
    }

    /// Accepts the certificate for signatures from `address`, or takes that
    /// back.
    pub(crate) async fn set_smime_trusted(
        self,
        fingerprint: String,
        address: String,
        trusted: bool,
    ) -> Result<(), Message> {
        self.send(if trusted {
            Command::TrustSmimeCertificate {
                fingerprint,
                address,
            }
        } else {
            Command::UntrustSmimeCertificate {
                fingerprint,
                address,
            }
        })
        .await
    }

    pub(crate) async fn add_directory(self, directory: NewDirectory) -> Result<(), Message> {
        self.send(Command::AddDirectory(directory)).await
    }

    pub(crate) async fn remove_directory(self, id: DirectoryId) -> Result<(), Message> {
        self.send(Command::RemoveDirectory { id }).await
    }

    pub(crate) async fn search_directories(
        self,
        query: String,
    ) -> Result<Vec<DirectoryEntry>, Message> {
        match self.request(Query::DirectorySearch { query }).await? {
            Response::DirectorySearch(entries) => Ok(entries),
            _ => Err(Message::Internal("expected directory entries".to_owned())),
        }
    }
}
