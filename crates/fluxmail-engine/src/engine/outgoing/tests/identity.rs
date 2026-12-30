//! An identity the mail server keeps is edited on the server first, so that
//! the sync that mirrors the server's identities keeps the edit; one made or
//! removed here goes through the server first as well (JMAP).

use std::collections::BTreeMap;
use std::sync::MutexGuard;
use std::sync::mpsc::{self, Receiver as GateReceiver};
use std::time::Duration;

use fluxmail_proto::{
    AclEntry, AclRights, GmailSettings, Identity, JmapAccount, MessageFlags, SearchCriteria,
    SharingPrincipal,
};

use super::*;
use crate::{
    BackfillPage, Delta, IdleOutcome, Interrupt, RemoteFolder, RemoteItem, ServerIdentity,
    StoreConnector, StoreSession,
};

/// What the fake server keeps and was asked.
#[derive(Default)]
pub(super) struct ServerState {
    pub(super) identities: Vec<ServerIdentity>,
    /// The identities the server was asked to change, in order.
    pub(super) updates: Vec<Identity>,
    /// The identities the server was asked to make, in order.
    pub(super) created: Vec<IdentityFields>,
    /// The ids of the identities the server was asked to delete, in order.
    pub(super) destroyed: Vec<String>,
    /// How many times the server was asked for its identities.
    pub(super) listings: usize,
    /// Refuses every change with this error while set.
    pub(super) refusal: Option<RemoteError>,
    pub(super) gate: Option<GateReceiver<()>>,
    /// ConfigureAccount checks the credentials before it opens the worker.
    pub(super) verify_before_gate: bool,
    /// The folders made on the server: parent, name and role asked for.
    pub(super) made: Vec<(Option<String>, String, Option<MailboxRole>)>,
    /// What the session lists as the person's accounts.
    pub(super) accounts: Vec<JmapAccount>,
    /// The mailbox the server chooses when the person asks for its default.
    pub(super) preferred: Option<String>,
    /// Simulates a connector returning the wrong account despite a selection.
    pub(super) forced: Option<String>,
    /// Enables body reads, flag edits and submission on this fake while
    /// recording the account used by each mail operation.
    pub(super) accesses: Option<Vec<(&'static str, String)>>,
    /// The mail in the inbox of each of `accounts`, by the account's id.
    pub(super) mail: BTreeMap<String, Vec<RemoteItem>>,
    /// The server shares mailboxes (JMAP principals).
    pub(super) sharing: bool,
    pub(super) principals: Vec<SharingPrincipal>,
    /// The sharing of each folder, by the folder's server id.
    pub(super) acls: BTreeMap<String, Vec<AclEntry>>,
    /// The rights the server was asked to set: folder, identifier, rights.
    pub(super) acl_changes: Vec<(String, String, String)>,
}

/// A mail server that keeps sending identities, as JMAP and Gmail do: it
/// applies the change it is asked for and lists the result.
#[derive(Clone, Default)]
pub(super) struct Server {
    state: Arc<Mutex<ServerState>>,
    /// The one of its accounts a session has open, when it was named.
    opened: Option<String>,
}

impl Server {
    pub(super) fn new(identities: Vec<ServerIdentity>) -> Self {
        Self {
            state: Arc::new(Mutex::new(ServerState {
                identities,
                ..ServerState::default()
            })),
            opened: None,
        }
    }

    pub(super) fn state(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap()
    }

    fn accessed(&self, operation: &'static str) -> bool {
        let mut state = self.state();
        let Some(accesses) = state.accesses.as_mut() else {
            return false;
        };
        accesses.push((operation, self.opened.clone().unwrap_or_default()));
        true
    }

    /// Refuses `account` once the person may not open it any more.
    fn available(&self, account: Option<&str>) -> Result<(), RemoteError> {
        let gone = |wanted: &str| !self.state().accounts.iter().any(|known| known.id == wanted);
        if account.is_some_and(gone) {
            return Err(RemoteError::new(
                RemoteErrorKind::MailboxUnavailable,
                "no such mailbox",
            ));
        }
        Ok(())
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
        let gate = {
            let mut state = self.state();
            if std::mem::take(&mut state.verify_before_gate) {
                None
            } else {
                state.gate.take()
            }
        };
        if let Some(gate) = gate {
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(Box::new(self.clone()))
    }

    fn connect_account(
        &self,
        endpoint: &str,
        login: &Login<'_>,
        account: Option<&str>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        let opened = {
            let state = self.state();
            state
                .forced
                .clone()
                .or_else(|| account.map(str::to_owned))
                .or_else(|| state.preferred.clone())
        };
        self.available(opened.as_deref())?;
        Self {
            state: Arc::clone(&self.state),
            opened,
        }
        .connect(endpoint, login)
    }

    fn accounts(&self, _: &str, _: &Login<'_>) -> Result<Vec<JmapAccount>, RemoteError> {
        Ok(self.state().accounts.clone())
    }
}

impl StoreSession for Server {
    fn opened_account(&self) -> Option<&str> {
        self.opened.as_deref()
    }

    fn features(&self) -> StoreFeatures {
        StoreFeatures {
            sharing: self.state().sharing,
            ..StoreFeatures::default()
        }
    }

    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        self.accessed("folders");
        self.available(self.opened.as_deref())?;
        let mut folders = vec![RemoteFolder {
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
        }];
        for (index, (parent, name, role)) in self.state().made.iter().enumerate() {
            folders.push(RemoteFolder {
                id: format!("made{index}"),
                parent: parent.clone(),
                name: name.clone(),
                role: *role,
                total: 0,
                unread: 0,
                subscribed: true,
                color: None,
                shared: false,
                rights: None,
            });
        }
        Ok(folders)
    }

    fn changes(&mut self, folder: &str, since: Option<&str>, _: u32) -> Result<Delta, RemoteError> {
        self.accessed("changes");
        let mail = match &self.opened {
            Some(opened) if folder == "inbox" && since.is_none() => {
                self.state().mail.get(opened).cloned()
            }
            _ => None,
        }
        .unwrap_or_default();
        Ok(Delta {
            arrived: mail.iter().map(|item| item.id.clone()).collect(),
            upserted: mail,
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
        if self.accessed("body") {
            return Ok(Some(b"Subject: review\r\n\r\nMinutes".to_vec()));
        }
        unexpected()
    }

    fn fetch_part(&mut self, _: &str, _: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        unexpected()
    }

    fn set_flags(&mut self, _: &[crate::RemoteEdit]) -> Result<(), RemoteError> {
        if self.accessed("flags") {
            return Ok(());
        }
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

    fn destroy(&mut self, _: &[String], _: &str) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn unread_ids(&mut self, _: &str, _: i64) -> Result<Vec<String>, RemoteError> {
        unexpected()
    }

    fn mark_read(&mut self, _: &[String]) -> Result<(), RemoteError> {
        unexpected()
    }

    fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        role: Option<MailboxRole>,
    ) -> Result<String, RemoteError> {
        self.accessed("create");
        let mut state = self.state();
        if let Some(refusal) = state.refusal.clone() {
            return Err(refusal);
        }
        state
            .made
            .push((parent.map(str::to_owned), name.to_owned(), role));
        Ok(format!("made{}", state.made.len() - 1))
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
        if self.accessed("submit") {
            return Ok(());
        }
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

    fn create_identity(&mut self, identity: &IdentityFields) -> Result<String, RemoteError> {
        let mut state = self.state();
        state.created.push(identity.clone());
        if let Some(refusal) = state.refusal.clone() {
            return Err(refusal);
        }
        let remote_id = format!("made-identity-{}", state.created.len());
        state.identities.push(ServerIdentity {
            remote_id: remote_id.clone(),
            name: identity.name.clone(),
            address: identity.address.clone(),
            reply_to: identity.reply_to.clone(),
            signature: identity.signature.clone(),
            signature_html: identity.signature_html.clone(),
            is_default: false,
        });
        Ok(remote_id)
    }

    fn destroy_identity(&mut self, remote_id: &str) -> Result<(), RemoteError> {
        let mut state = self.state();
        state.destroyed.push(remote_id.to_owned());
        if let Some(refusal) = state.refusal.clone() {
            return Err(refusal);
        }
        state
            .identities
            .retain(|identity| identity.remote_id != remote_id);
        Ok(())
    }

    fn principals(&mut self) -> Result<Vec<SharingPrincipal>, RemoteError> {
        Ok(self.state().principals.clone())
    }

    fn folder_acl(&mut self, folder: &str) -> Result<Vec<AclEntry>, RemoteError> {
        Ok(self.state().acls.get(folder).cloned().unwrap_or_default())
    }

    fn folder_acl_rights(&mut self, _: &str, _: &str) -> Result<AclRights, RemoteError> {
        Ok(AclRights {
            required: String::new(),
            optional: vec!["lr".to_owned(), "s".to_owned()],
        })
    }

    fn set_folder_acl(
        &mut self,
        folder: &str,
        identifier: &str,
        rights: &str,
    ) -> Result<(), RemoteError> {
        let mut state = self.state();
        state
            .acl_changes
            .push((folder.to_owned(), identifier.to_owned(), rights.to_owned()));
        let list = state.acls.entry(folder.to_owned()).or_default();
        list.retain(|entry| entry.identifier != identifier);
        list.push(AclEntry {
            identifier: identifier.to_owned(),
            rights: rights.to_owned(),
            others: Vec::new(),
        });
        Ok(())
    }

    fn delete_folder_acl(&mut self, folder: &str, identifier: &str) -> Result<(), RemoteError> {
        let mut state = self.state();
        state
            .acls
            .entry(folder.to_owned())
            .or_default()
            .retain(|entry| entry.identifier != identifier);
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

pub(super) struct Harness {
    pub(super) fixture: Fixture,
    pub(super) engine: Engine,
    pub(super) events: Receiver<Event>,
    pub(super) account: AccountId,
}

impl Harness {
    /// An engine whose account (a JMAP or Gmail one, as `settings` says) is
    /// synced with `server` once.
    pub(super) fn start(settings: &ServerSettings, server: &Server) -> Self {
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
            fixture,
            engine,
            events,
            account,
        }
    }

    pub(super) fn identities(&self) -> Vec<Identity> {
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
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        })
    }

    pub(super) fn sync(&self) {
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
                    signature_position: fluxmail_proto::SignaturePosition::default(),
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

fn fields(name: &str, address: &str) -> IdentityFields {
    IdentityFields {
        name: name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default: false,
        signature_position: fluxmail_proto::SignaturePosition::default(),
    }
}

#[test]
fn a_gmail_identity_made_here_is_edited_without_asking_the_server() {
    let settings = ServerSettings::Gmail(GmailSettings::default());
    let server = two_identities();
    let harness = Harness::start(&settings, &server);
    harness
        .engine
        .execute(Command::AddIdentity {
            account: harness.account,
            fields: fields("Local", "local@example.com"),
        })
        .unwrap();
    let local = harness
        .identities()
        .into_iter()
        .find(|identity| identity.address.as_str() == "local@example.com")
        .unwrap();
    assert_eq!(local.remote_id, None);
    assert!(server.state().created.is_empty());

    harness.edit(&local, "Renamed").unwrap();

    assert!(server.state().updates.is_empty());
    let edited = harness
        .identities()
        .into_iter()
        .find(|identity| identity.id == local.id)
        .unwrap();
    assert_eq!(edited.name, "Renamed");
    assert_eq!(edited.signature, "Ada");

    // Removing one never reaches the server either.
    harness
        .engine
        .execute(Command::RemoveIdentity { id: local.id })
        .unwrap();
    assert!(server.state().destroyed.is_empty());
}

fn jmap() -> ServerSettings {
    let [jmap, _] = stores();
    jmap
}

#[test]
fn a_jmap_identity_is_made_on_the_server_and_bound_to_it() {
    let server = two_identities();
    let harness = Harness::start(&jmap(), &server);

    harness
        .engine
        .execute(Command::AddIdentity {
            account: harness.account,
            fields: fields("Support", "support@example.com"),
        })
        .unwrap();

    let asked = server.state().created.clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].address.as_str(), "support@example.com");
    assert_eq!(asked[0].name, "Support");
    let support = harness.bound("made-identity-1");
    assert_eq!(support.address.as_str(), "support@example.com");
    // The sync that lists the server's identities finds this one there and
    // keeps it: no second copy.
    harness.sync();
    assert_eq!(harness.identities().len(), 3);
    assert_eq!(harness.bound("made-identity-1").id, support.id);
}

#[test]
fn a_jmap_server_that_refuses_the_address_makes_no_identity_here() {
    let server = two_identities();
    let harness = Harness::start(&jmap(), &server);
    let before = harness.identities();
    server.state().refusal = Some(RemoteError::new(
        RemoteErrorKind::Protocol,
        "Identity/set: forbiddenFrom",
    ));

    let error = harness
        .engine
        .execute(Command::AddIdentity {
            account: harness.account,
            fields: fields("Boss", "boss@other.example"),
        })
        .unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote)
            if remote.kind == RemoteErrorKind::Protocol && remote.message.contains("forbiddenFrom")),
        "{error:?}"
    );
    assert_eq!(server.state().created.len(), 1);
    assert_eq!(harness.identities(), before);
    harness.sync();
    assert_eq!(harness.identities(), before);
}

#[test]
fn a_jmap_identity_is_deleted_on_the_server_before_it_goes_here() {
    let server = two_identities();
    let harness = Harness::start(&jmap(), &server);
    let alias = harness.bound("s2");

    harness
        .engine
        .execute(Command::RemoveIdentity { id: alias.id })
        .unwrap();

    assert_eq!(server.state().destroyed, ["s2"]);
    assert_eq!(harness.identities().len(), 1);
    // What the server keeps no more does not come back.
    harness.sync();
    assert_eq!(harness.identities().len(), 1);
}

#[test]
fn a_jmap_identity_the_server_keeps_stays_here_too() {
    let server = two_identities();
    let harness = Harness::start(&jmap(), &server);
    let before = harness.identities();
    server.state().refusal = Some(RemoteError::new(
        RemoteErrorKind::Protocol,
        "Identity/set: forbidden",
    ));

    let error = harness
        .engine
        .execute(Command::RemoveIdentity {
            id: harness.bound("s2").id,
        })
        .unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Protocol),
        "{error:?}"
    );
    assert_eq!(server.state().destroyed, ["s2"]);
    assert_eq!(harness.identities(), before);

    // The last identity is refused without asking the server at all.
    server.state().refusal = None;
    harness
        .engine
        .execute(Command::RemoveIdentity {
            id: harness.bound("s2").id,
        })
        .unwrap();
    let last = harness.bound("s1");
    let error = harness
        .engine
        .execute(Command::RemoveIdentity { id: last.id })
        .unwrap_err();
    assert!(matches!(error, Error::OutgoingInvalid(_)), "{error:?}");
    assert_eq!(server.state().destroyed, ["s2", "s2"]);
}
