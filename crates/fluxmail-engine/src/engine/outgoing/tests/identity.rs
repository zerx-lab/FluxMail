//! An identity the mail server keeps is edited on the server first, so that
//! the sync that mirrors the server's identities keeps the edit.

use std::sync::MutexGuard;
use std::sync::mpsc::{self, Receiver as GateReceiver};
use std::time::Duration;

use fluxmail_proto::{GmailSettings, Identity, MessageFlags, SearchCriteria};

use super::*;
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, RemoteFolder, RemoteItem, ServerIdentity,
    StoreConnector, StoreSession,
};

#[derive(Default)]
struct ServerState {
    identities: Vec<ServerIdentity>,
    /// The identities the server was asked to change, in order.
    updates: Vec<Identity>,
    /// How many times the server was asked for its identities.
    listings: usize,
    /// Refuses every change with this error while set.
    refusal: Option<RemoteError>,
    gate: Option<GateReceiver<()>>,
}

/// A mail server that keeps sending identities, as JMAP and Gmail do: it
/// applies the change it is asked for and lists the result.
#[derive(Clone, Default)]
struct Server(Arc<Mutex<ServerState>>);

impl Server {
    fn new(identities: Vec<ServerIdentity>) -> Self {
        Self(Arc::new(Mutex::new(ServerState {
            identities,
            ..ServerState::default()
        })))
    }

    fn state(&self) -> MutexGuard<'_, ServerState> {
        self.0.lock().unwrap()
    }
}

fn listed(remote_id: &str, name: &str, address: &str, is_default: bool) -> ServerIdentity {
    ServerIdentity {
        remote_id: remote_id.to_owned(),
        name: name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default,
    }
}

fn unexpected<T>() -> Result<T, RemoteError> {
    Err(RemoteError::new(
        RemoteErrorKind::Protocol,
        "unexpected store operation",
    ))
}

impl StoreConnector for Server {
    fn connect(&self, _: &str, _: &Login<'_>) -> Result<Box<dyn StoreSession>, RemoteError> {
        let gate = self.state().gate.take();
        if let Some(gate) = gate {
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(Box::new(self.clone()))
    }
}

impl StoreSession for Server {
    fn features(&self) -> StoreFeatures {
        StoreFeatures::default()
    }

    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        Ok(vec![RemoteFolder {
            id: "inbox".to_owned(),
            parent: None,
            name: "Inbox".to_owned(),
            role: Some(MailboxRole::Inbox),
            total: 0,
            unread: 0,
            subscribed: true,
            color: None,
            shared: false,
            rights: None,
        }])
    }

    fn changes(&mut self, _: &str, _: Option<&str>, _: u32) -> Result<Delta, RemoteError> {
        Ok(Delta {
            upserted: Vec::new(),
            removed: Vec::new(),
            state: "unchanged".into(),
            more: false,
            reset: false,
        })
    }

    fn older(&mut self, _: &str, _: &str, _: u32) -> Result<BackfillPage, RemoteError> {
        unexpected()
    }

    fn fetch_raw(&mut self, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn fetch_part(&mut self, _: &str, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn set_flags(&mut self, _: &[(String, MessageFlags, Vec<String>)]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn move_items(
        &mut self,
        _: &[String],
        _: &str,
        _: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn copy_items(&mut self, _: &[String], _: &str) -> Result<Vec<(String, String)>, RemoteError> {
        unexpected()
    }

    fn destroy(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn unread_ids(&mut self, _: &str, _: i64) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn mark_read(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn create_folder(&mut self, _: Option<&str>, _: &str) -> Result<String, RemoteError> {
        unexpected()
    }

    fn rename_folder(&mut self, _: &str, _: Option<&str>, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn delete_folder(&mut self, _: &str) -> Result<(), RemoteError> {
        unexpected()
    }

    fn set_subscribed(&mut self, _: &str, _: bool) -> Result<(), RemoteError> {
        unexpected()
    }

    fn append(
        &mut self,
        _: &str,
        _: &[u8],
        _: MessageFlags,
        _: Option<i64>,
    ) -> Result<String, RemoteError> {
        unexpected()
    }

    fn submit(&mut self, _: &[u8], _: &Envelope, _: Option<&str>) -> Result<(), RemoteError> {
        unexpected()
    }

    fn search(
        &mut self,
        _: Option<&str>,
        _: &SearchCriteria,
        _: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        unexpected()
    }

    fn quota(&mut self) -> Result<Vec<fluxmail_proto::Quota>, RemoteError> {
        unexpected()
    }

    fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        let mut state = self.state();
        state.listings += 1;
        Ok(state.identities.clone())
    }

    fn update_identity(&mut self, identity: &Identity) -> Result<(), RemoteError> {
        let mut state = self.state();
        state.updates.push(identity.clone());
        if let Some(refusal) = state.refusal.clone() {
            return Err(refusal);
        }
        let Some(kept) = state
            .identities
            .iter_mut()
            .find(|kept| Some(kept.remote_id.as_str()) == identity.remote_id.as_deref())
        else {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                "no such identity",
            ));
        };
        kept.name.clone_from(&identity.name);
        kept.reply_to.clone_from(&identity.reply_to);
        kept.signature.clone_from(&identity.signature);
        kept.signature_html.clone_from(&identity.signature_html);
        Ok(())
    }

    fn wait(&mut self, _: Duration) -> Result<IdleOutcome, RemoteError> {
        unexpected()
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn close(&mut self) {}
}

struct Harness {
    _fixture: Fixture,
    engine: Engine,
    events: Receiver<Event>,
    account: AccountId,
}

impl Harness {
    /// An engine whose account (a JMAP or Gmail one, as `settings` says) is
    /// synced with `server` once.
    fn start(settings: &ServerSettings, server: &Server) -> Self {
        let fixture = Fixture::new();
        let account = fixture.configured_account("ada@example.com").id;
        fixture
            .storage
            .clone()
            .set_account_settings(account, settings)
            .unwrap();
        let mut services = fixture.services();
        services.jmap = Box::new(server.clone());
        services.gmail = Box::new(server.clone());
        if matches!(settings, ServerSettings::Gmail(_)) {
            fixture
                .secrets
                .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
                .unwrap();
            services.authorizer = Box::new(NativeGrant(OAuthProvider::Google, TokenPurpose::Mail));
        }
        let (release, gate) = mpsc::channel();
        server.state().gate = Some(gate);
        let engine = Engine::new(services, manual_sync(20));
        let events = engine.subscribe();
        release.send(()).unwrap();
        until(&events, |event| {
            matches!(
                event,
                Event::SyncStateChanged(AccountSync {
                    state: SyncState::Idle,
                    ..
                })
            )
        });
        Self {
            _fixture: fixture,
            engine,
            events,
            account,
        }
    }

    fn identities(&self) -> Vec<Identity> {
        self.engine.identities().unwrap()
    }

    /// The identity the server calls `remote_id`.
    fn bound(&self, remote_id: &str) -> Identity {
        self.identities()
            .into_iter()
            .find(|identity| identity.remote_id.as_deref() == Some(remote_id))
            .unwrap_or_else(|| panic!("no identity bound to {remote_id}"))
    }

    fn edit(&self, identity: &Identity, name: &str) -> Result<(), Error> {
        self.engine.execute(Command::UpdateIdentity {
            id: identity.id,
            fields: IdentityFields {
                name: name.to_owned(),
                address: identity.address.clone(),
                reply_to: Some(EmailAddress::parse("replies@example.org").unwrap()),
                signature: "Ada".to_owned(),
                signature_html: Some("<b>Ada</b>".to_owned()),
                is_default: identity.is_default,
            },
        })
    }

    fn sync(&self) {
        sync(&self.engine, &self.events, self.account);
    }
}

fn stores() -> [ServerSettings; 2] {
    [
        ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.com/jmap".to_owned(),
            username: "ada@example.com".to_owned(),
            auth: fluxmail_proto::Auth::Password,
            account_id: None,
        }),
        ServerSettings::Gmail(GmailSettings::default()),
    ]
}

fn two_identities() -> Server {
    Server::new(vec![
        listed("s1", "Ada", "ada@example.com", true),
        listed("s2", "Alias", "alias@example.com", false),
    ])
}

#[test]
fn an_edit_of_a_server_identity_is_written_to_the_server_and_survives_the_next_sync() {
    for settings in stores() {
        let server = two_identities();
        let harness = Harness::start(&settings, &server);
        assert_eq!(harness.identities().len(), 2, "{settings:?}");
        let before = harness.bound("s1");
        let listings = server.state().listings;

        harness.edit(&before, "Ada Lovelace").unwrap();

        let asked = server.state().updates.clone();
        assert_eq!(asked.len(), 1, "{settings:?}");
        assert_eq!(asked[0].remote_id.as_deref(), Some("s1"));
        assert_eq!(asked[0].name, "Ada Lovelace");
        assert_eq!(asked[0].address, before.address);
        assert_eq!(asked[0].signature, "Ada");
        assert_eq!(asked[0].signature_html.as_deref(), Some("<b>Ada</b>"));
        assert_eq!(
            asked[0].reply_to.as_ref().map(EmailAddress::as_str),
            Some("replies@example.org")
        );

        // The sync that lists the server's identities again gives the same
        // identity back: the edit is the server's now, not undone.
        harness.sync();
        assert!(server.state().listings > listings, "{settings:?}");
        let after = harness.bound("s1");
        assert_eq!(after.id, before.id);
        assert_eq!(after.name, "Ada Lovelace", "{settings:?}");
        assert_eq!(after.signature, "Ada");
        assert_eq!(after.signature_html.as_deref(), Some("<b>Ada</b>"));
        assert_eq!(
            after.reply_to.as_ref().map(EmailAddress::as_str),
            Some("replies@example.org")
        );
        assert_eq!(harness.identities().len(), 2);
    }
}

#[test]
fn an_edit_the_server_cannot_take_is_reported_and_changes_nothing_here() {
    for kind in [RemoteErrorKind::Protocol, RemoteErrorKind::Unreachable] {
        for settings in stores() {
            let server = two_identities();
            let harness = Harness::start(&settings, &server);
            let before = harness.identities();
            server.state().refusal = Some(RemoteError::new(kind, "not now"));

            let error = harness
                .edit(&harness.bound("s1"), "Ada Lovelace")
                .unwrap_err();

            assert!(
                matches!(&error, Error::Remote(remote) if remote.kind == kind),
                "{settings:?} {kind:?}: {error:?}"
            );
            assert_eq!(harness.identities(), before, "{settings:?} {kind:?}");
            // What the server keeps is still what the next sync shows.
            harness.sync();
            assert_eq!(harness.identities(), before, "{settings:?} {kind:?}");

            // Once it takes the edit, the edit stands.
            server.state().refusal = None;
            harness.edit(&harness.bound("s1"), "Ada Lovelace").unwrap();
            assert_eq!(harness.bound("s1").name, "Ada Lovelace");
        }
    }
}

#[test]
fn the_address_a_server_knows_an_identity_by_cannot_be_changed() {
    for settings in stores() {
        let server = two_identities();
        let harness = Harness::start(&settings, &server);
        let before = harness.identities();
        let alias = harness.bound("s2");

        let error = harness
            .engine
            .execute(Command::UpdateIdentity {
                id: alias.id,
                fields: IdentityFields {
                    name: alias.name.clone(),
                    address: EmailAddress::parse("other@example.com").unwrap(),
                    reply_to: None,
                    signature: String::new(),
                    signature_html: None,
                    is_default: false,
                },
            })
            .unwrap_err();

        assert!(
            matches!(error, Error::OutgoingInvalid(_)),
            "{settings:?}: {error:?}"
        );
        assert!(server.state().updates.is_empty());
        assert_eq!(harness.identities(), before);
    }
}

#[test]
fn an_identity_made_here_is_edited_without_asking_the_server() {
    for settings in stores() {
        let server = two_identities();
        let harness = Harness::start(&settings, &server);
        harness
            .engine
            .execute(Command::AddIdentity {
                account: harness.account,
                fields: IdentityFields {
                    name: "Local".to_owned(),
                    address: EmailAddress::parse("local@example.com").unwrap(),
                    reply_to: None,
                    signature: String::new(),
                    signature_html: None,
                    is_default: false,
                },
            })
            .unwrap();
        let local = harness
            .identities()
            .into_iter()
            .find(|identity| identity.address.as_str() == "local@example.com")
            .unwrap();
        assert_eq!(local.remote_id, None);

        harness.edit(&local, "Renamed").unwrap();

        assert!(server.state().updates.is_empty(), "{settings:?}");
        let edited = harness
            .identities()
            .into_iter()
            .find(|identity| identity.id == local.id)
            .unwrap();
        assert_eq!(edited.name, "Renamed");
        assert_eq!(edited.signature, "Ada");
    }
}
