use fluxmail_proto::{Failure, FailureKind};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxmail_proto::{
    AccountId, AccountSync, Command, Event, FollowUp, GraphSettings, KeywordColor, KeywordHue,
    MailboxRole, MessageFlags, OAuthProvider, PartId, Priority, Query, Quota, Response,
    SearchCriteria, SearchSnippet, ServerSettings, SyncState,
};

use super::*;
use crate::ops::Origin;
use crate::shared::Shared;
use crate::testing::{Fixture, manual_sync};
use crate::{
    AuthError, Authorizer, BackfillPage, Delta, Engine, Envelope, IdleOutcome, Interrupt, Login,
    PendingGrant, Refreshed, RemoteFolder, RemoteItem, RemoteReceipt, SearchHits, SecretSlot,
    Secrets, ServerIdentity, StoreConnector, StoreFeatures, Token, TokenPurpose,
};

pub(crate) enum Action {
    Connect {
        username: &'static str,
        bearer: &'static str,
    },
    Folders(Vec<RemoteFolder>),
    Delta(&'static str, Option<&'static str>, Delta),
    PageFailure(RemoteError),
    Older(&'static str, &'static str, Vec<RemoteItem>),
    Backfill(&'static str, &'static str, Vec<RemoteItem>, &'static str),
    Search(&'static str, SearchCriteria, Vec<RemoteItem>),
    /// A search answered with the excerpts the server marked: `(item id, excerpt)`.
    Hits(
        &'static str,
        SearchCriteria,
        Vec<RemoteItem>,
        Vec<(&'static str, &'static str)>,
    ),
    Thread(&'static str, Result<Vec<RemoteItem>, RemoteError>),
    Raw(&'static str, Vec<u8>),
    Body(&'static str, Box<fluxmail_proto::MessageBody>),
    Part(&'static str, &'static str, Vec<u8>),
    PartRange(&'static str, &'static str, u64, u64, Vec<u8>),
    Flags(Vec<(String, MessageFlags, Vec<String>)>),
    Move(
        &'static str,
        &'static str,
        &'static str,
        Result<&'static str, RemoteError>,
    ),
    Copy(
        &'static str,
        &'static str,
        Result<&'static str, RemoteError>,
    ),
    Destroy(Vec<&'static str>, Result<(), RemoteError>),
    Unread(&'static str, i64, Result<Vec<&'static str>, RemoteError>),
    MarkRead(Vec<&'static str>, Result<(), RemoteError>),
    Changed,
    Wait {
        entered: SyncSender<()>,
        cancelled: Receiver<()>,
    },
    Closed(SyncSender<()>),
    Quotas(Vec<Quota>),
    /// The messages (by server id) moved to the Focused tab or the Other tab.
    Focused(Vec<&'static str>, bool),
    /// The colors the server gives its keywords.
    KeywordColors(Vec<KeywordColor>),
    /// A keyword given a color.
    ColorKeyword(&'static str, KeywordHue),
    /// The identities the server lists, for the sync that mirrors them.
    Identities(Vec<ServerIdentity>),
    /// A read receipt the server is asked to send.
    Receipt {
        message: &'static str,
        from: &'static str,
        subject: &'static str,
        text: String,
        result: Result<(), RemoteError>,
    },
    DeleteFolder(&'static str),
    Submit {
        raw: Vec<u8>,
        envelope: Envelope,
        sent_folder: Option<String>,
        result: Result<(), RemoteError>,
    },
    Append {
        folder: &'static str,
        raw: Vec<u8>,
        flags: MessageFlags,
        received: Option<i64>,
        id: &'static str,
    },
    AppendReplacing {
        old: &'static str,
        new: &'static str,
    },
}

#[derive(Clone, Default)]
pub(crate) struct Script {
    actions: Arc<Mutex<VecDeque<Action>>>,
    features: StoreFeatures,
    cancel: Option<Arc<Cancel>>,
    connects: Arc<AtomicUsize>,
    /// The Pub/Sub sessions opened: topic, subscription and bearer token.
    pubsubs: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl Script {
    pub(crate) fn new(actions: impl IntoIterator<Item = Action>) -> Self {
        Self {
            actions: Arc::new(Mutex::new(actions.into_iter().collect())),
            features: StoreFeatures::default(),
            cancel: None,
            connects: Arc::default(),
            pubsubs: Arc::default(),
        }
    }

    /// The session offers `features`.
    pub(crate) fn with_features(mut self, features: StoreFeatures) -> Self {
        self.features = features;
        self
    }

    /// How many sessions were opened.
    pub(crate) fn connects(&self) -> usize {
        self.connects.load(Ordering::Acquire)
    }

    /// The Pub/Sub sessions opened, as (topic, subscription, bearer token).
    pub(crate) fn pubsubs(&self) -> Vec<(String, String, String)> {
        self.pubsubs.lock().unwrap().clone()
    }

    fn next(&self) -> Option<Action> {
        self.actions.lock().unwrap().pop_front()
    }

    /// The next action when `wanted` holds of it; it stays queued otherwise.
    fn next_if(&self, wanted: impl Fn(&Action) -> bool) -> Option<Action> {
        let mut actions = self.actions.lock().unwrap();
        if actions.front().is_some_and(wanted) {
            actions.pop_front()
        } else {
            None
        }
    }

    pub(crate) fn assert_done(&self) {
        assert!(self.actions.lock().unwrap().is_empty());
    }
}

struct Cancel(SyncSender<()>);

impl Interrupt for Cancel {
    fn interrupt(&self) {
        let _sent = self.0.try_send(());
    }
}

impl StoreConnector for Script {
    #[expect(clippy::panic_in_result_fn, reason = "Assert the scripted store login")]
    fn connect(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        self.connects.fetch_add(1, Ordering::AcqRel);
        let mut actions = self.actions.lock().unwrap();
        if let Some(Action::Connect { username, bearer }) = actions.front() {
            assert_eq!(endpoint, "");
            assert_eq!(login.username, *username);
            assert!(
                matches!(login.credential, crate::Credential::Bearer(token) if token == *bearer)
            );
            actions.pop_front();
        }
        Ok(Box::new(self.clone()))
    }

    fn connect_pubsub(
        &self,
        endpoint: &str,
        login: &Login<'_>,
        pubsub: &crate::PubSub<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        let token = match login.credential {
            crate::Credential::Bearer(token) => token.to_owned(),
            _ => String::new(),
        };
        self.pubsubs.lock().unwrap().push((
            pubsub.topic.to_owned(),
            pubsub.subscription.to_owned(),
            token,
        ));
        self.connect(endpoint, login)
    }
}

impl StoreSession for Script {
    fn features(&self) -> StoreFeatures {
        self.features
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected folder calls fail the test"
    )]
    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        let Some(Action::Folders(folders)) = self.next() else {
            panic!("expected folders")
        };
        Ok(folders)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted delta request"
    )]
    fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        _limit: u32,
    ) -> Result<Delta, RemoteError> {
        let Some(Action::Delta(expected_folder, expected_state, result)) = self.next() else {
            panic!("unexpected delta for {folder} from {state:?}")
        };
        assert_eq!((folder, state), (expected_folder, expected_state));
        Ok(result)
    }

    fn take_sync_error(&mut self) -> Option<RemoteError> {
        match self.next_if(|action| matches!(action, Action::PageFailure(_))) {
            Some(Action::PageFailure(error)) => Some(error),
            _ => None,
        }
    }

    fn checkpoint_has_older(&self, state: Option<&str>) -> Option<bool> {
        state
            .filter(|state| state.starts_with("cursor-"))
            .map(|state| state != "cursor-done")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted pagination request"
    )]
    fn older(
        &mut self,
        folder: &str,
        oldest: &str,
        _count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        let (expected_folder, expected_boundary, items, state) = match self.next() {
            Some(Action::Older(folder, oldest, items)) => (folder, oldest, items, None),
            Some(Action::Backfill(folder, cursor, items, next)) => {
                (folder, cursor, items, Some(next.to_owned()))
            }
            _ => panic!("expected older"),
        };
        assert_eq!((folder, oldest), (expected_folder, expected_boundary));
        Ok(BackfillPage { items, state })
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted message fetch"
    )]
    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let Some(Action::Raw(expected, raw)) = self.next() else {
            panic!("expected raw")
        };
        assert_eq!(id, expected);
        Ok(Some(raw))
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted structured body fetch"
    )]
    fn fetch_body(
        &mut self,
        id: &str,
        message: fluxmail_proto::MessageId,
    ) -> Result<Option<fluxmail_proto::MessageBody>, RemoteError> {
        match self.next_if(|action| matches!(action, Action::Body(_, _))) {
            Some(Action::Body(expected, mut body)) => {
                assert_eq!(id, expected);
                body.id = message;
                Ok(Some(*body))
            }
            _ => Ok(None),
        }
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected attachment fetches fail the test"
    )]
    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let Some(Action::Part(expected_id, expected_part, bytes)) = self.next() else {
            panic!("unexpected server attachment request")
        };
        assert_eq!((id, part), (expected_id, expected_part));
        Ok(Some(bytes))
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected attachment range fetches fail the test"
    )]
    fn fetch_part_range(
        &mut self,
        id: &str,
        part: &str,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        let Some(Action::PartRange(expected_id, expected_part, exp_off, exp_len, bytes)) =
            self.next()
        else {
            panic!("unexpected server attachment range request")
        };
        assert_eq!(
            (id, part, offset, length),
            (expected_id, expected_part, exp_off, exp_len)
        );
        Ok(Some(bytes))
    }
    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted flag changes"
    )]
    fn set_flags(
        &mut self,
        changes: &[(String, MessageFlags, Vec<String>)],
    ) -> Result<(), RemoteError> {
        let Some(Action::Flags(expected)) = self.next() else {
            panic!("expected flags")
        };
        assert_eq!(changes, expected);
        Ok(())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted move request"
    )]
    fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let Some(Action::Move(id, expected_from, expected_to, result)) = self.next() else {
            panic!("expected move")
        };
        assert_eq!(
            (ids, from, to),
            ([id.to_owned()].as_slice(), expected_from, expected_to)
        );
        result.map(|new| vec![(id.to_owned(), new.to_owned())])
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted copy request"
    )]
    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let Some(Action::Copy(id, expected_to, result)) = self.next() else {
            panic!("expected copy")
        };
        assert_eq!((ids, to), ([id.to_owned()].as_slice(), expected_to));
        result.map(|new| vec![(id.to_owned(), new.to_owned())])
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted deletion request"
    )]
    fn destroy(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        let Some(Action::Destroy(expected, result)) = self.next() else {
            panic!("expected delete")
        };
        assert_eq!(ids, expected);
        result
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted unread listing"
    )]
    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        let Some(Action::Unread(expected_folder, expected_before, result)) = self.next() else {
            panic!("expected unread listing")
        };
        assert_eq!((folder, before), (expected_folder, expected_before));
        result.map(|ids| ids.into_iter().map(str::to_owned).collect())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted mark-read request"
    )]
    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        let Some(Action::MarkRead(expected, result)) = self.next() else {
            panic!("expected mark read")
        };
        assert_eq!(ids, expected);
        result
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected folder creation fails the test"
    )]
    fn create_folder(
        &mut self,
        _parent: Option<&str>,
        _name: &str,
        _role: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        panic!("unexpected folder creation")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected folder renames fail the test"
    )]
    fn rename_folder(
        &mut self,
        _id: &str,
        _parent: Option<&str>,
        _name: &str,
    ) -> Result<(), RemoteError> {
        panic!("unexpected folder rename")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted folder deletion"
    )]
    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        let Some(Action::DeleteFolder(expected)) = self.next() else {
            panic!("unexpected folder deletion")
        };
        assert_eq!(id, expected);
        Ok(())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected subscription changes fail the test"
    )]
    fn set_subscribed(&mut self, _id: &str, _subscribed: bool) -> Result<(), RemoteError> {
        panic!("unexpected folder subscription")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted message append"
    )]
    fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        let Some(Action::Append {
            folder: expected_folder,
            raw: expected_raw,
            flags: expected_flags,
            received: expected_received,
            id,
        }) = self.next()
        else {
            panic!("unexpected append")
        };
        assert_eq!(
            (folder, raw, flags, received),
            (
                expected_folder,
                expected_raw.as_slice(),
                expected_flags,
                expected_received
            )
        );
        Ok(id.to_owned())
    }

    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        let native = {
            let mut actions = self.actions.lock().unwrap();
            if matches!(actions.front(), Some(Action::AppendReplacing { .. })) {
                actions.pop_front()
            } else {
                None
            }
        };
        if let Some(Action::AppendReplacing { old, new }) = native {
            if old != replaces {
                return Err(RemoteError::new(
                    RemoteErrorKind::Protocol,
                    "unexpected replacement id",
                ));
            }
            Ok((new.into(), true))
        } else {
            self.append(folder, raw, flags, received)
                .map(|id| (id, false))
        }
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted submission request"
    )]
    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        let Some(Action::Submit {
            raw: expected,
            envelope: expected_envelope,
            sent_folder: expected_folder,
            result,
        }) = self.next()
        else {
            panic!("expected submission")
        };
        assert_eq!(raw, expected);
        assert_eq!(*envelope, expected_envelope);
        assert_eq!(sent_folder, expected_folder.as_deref());
        result
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted search request"
    )]
    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        _limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        let Some(Action::Search(expected_folder, expected_criteria, result)) = self.next() else {
            panic!("expected search")
        };
        assert_eq!(
            (folder, criteria),
            (Some(expected_folder), &expected_criteria)
        );
        Ok(result)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted search request"
    )]
    fn search_hits(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<SearchHits, RemoteError> {
        let Some(Action::Hits(expected_folder, expected_criteria, items, snippets)) =
            self.next_if(|action| matches!(action, Action::Hits(..)))
        else {
            return self
                .search(folder, criteria, limit)
                .map(|items| SearchHits {
                    items,
                    snippets: Vec::new(),
                });
        };
        assert_eq!(
            (folder, criteria),
            (Some(expected_folder), &expected_criteria)
        );
        Ok(SearchHits {
            items,
            snippets: snippets
                .into_iter()
                .map(|(id, text)| (id.to_owned(), text.to_owned()))
                .collect(),
        })
    }

    fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        match self.next_if(|action| matches!(action, Action::Identities(_))) {
            Some(Action::Identities(identities)) => Ok(identities),
            _ => Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not list sender identities",
            )),
        }
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted read receipt"
    )]
    fn send_receipt(&mut self, receipt: &RemoteReceipt<'_>) -> Result<(), RemoteError> {
        let Some(Action::Receipt {
            message,
            from,
            subject,
            text,
            result,
        }) = self.next()
        else {
            panic!("expected a read receipt")
        };
        assert_eq!(
            (receipt.message, receipt.from, receipt.subject, receipt.text),
            (message, from, subject, text.as_str())
        );
        assert_eq!(receipt.reporting_ua, Some("FluxMail"));
        result
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted conversation request"
    )]
    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        let Some(Action::Thread(expected, result)) = self.next() else {
            panic!("expected thread")
        };
        assert_eq!(id, expected);
        result
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected quota calls fail the test"
    )]
    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        let Some(Action::Quotas(quotas)) = self.next() else {
            panic!("expected quota query")
        };
        Ok(quotas)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted Focused Inbox change"
    )]
    fn set_focused(&mut self, ids: &[String], focused: bool) -> Result<(), RemoteError> {
        let Some(Action::Focused(expected, expected_focused)) = self.next() else {
            panic!("expected a Focused Inbox change")
        };
        assert_eq!(ids, expected.as_slice());
        assert_eq!(focused, expected_focused);
        Ok(())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected keyword color reads fail the test"
    )]
    fn keyword_colors(&mut self) -> Result<Vec<KeywordColor>, RemoteError> {
        let Some(Action::KeywordColors(colors)) = self.next() else {
            panic!("expected a keyword color read")
        };
        Ok(colors)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted keyword color change"
    )]
    fn set_keyword_color(&mut self, keyword: &str, color: KeywordHue) -> Result<(), RemoteError> {
        let Some(Action::ColorKeyword(expected, expected_color)) = self.next() else {
            panic!("expected a keyword color change")
        };
        assert_eq!((keyword, color), (expected, expected_color));
        Ok(())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected push waits fail the test"
    )]
    fn wait(&mut self, _timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        match self.next() {
            Some(Action::Changed) => Ok(IdleOutcome::Changed),
            Some(Action::Wait { entered, cancelled }) => {
                entered.send(()).unwrap();
                cancelled.recv_timeout(Duration::from_secs(3)).unwrap();
                Err(RemoteError::new(
                    RemoteErrorKind::Unreachable,
                    "interrupted",
                ))
            }
            _ => panic!("unexpected wait"),
        }
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        self.cancel
            .clone()
            .map(|handle| handle as Arc<dyn Interrupt>)
    }

    fn close(&mut self) {
        let mut actions = self.actions.lock().unwrap();
        if matches!(actions.front(), Some(Action::Closed(_)))
            && let Some(Action::Closed(done)) = actions.pop_front()
        {
            done.send(()).unwrap();
        }
    }
}

struct Rig {
    fixture: Fixture,
    shared: Shared,
    signals: Signals,
    account: AccountId,
    placement: Placement,
}

impl Rig {
    fn new(placement: Placement) -> Self {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        Self {
            shared: Shared::new(fx.services(), manual_sync(3)),
            fixture: fx,
            signals: Signals::default(),
            account,
            placement,
        }
    }

    fn restart(&mut self) {
        self.shared = Shared::new(self.fixture.services(), manual_sync(3));
        self.signals = Signals::default();
    }

    fn ctx(&self) -> Ctx<'_> {
        Ctx {
            shared: &self.shared,
            account: self.account,
            signals: &self.signals,
        }
    }

    fn run(&self, script: &Script, scope: &Scope) -> Result<(), Error> {
        self.driver(script)
            .sync(&self.ctx(), scope, &mut |_| ControlFlow::Continue(()))
    }

    fn driver(&self, script: &Script) -> StoreDriver {
        StoreDriver::new(Box::new(script.clone()), self.placement, None)
    }

    fn mailbox(&self, remote: &str) -> StoredMailbox {
        self.shared
            .lock()
            .unwrap()
            .mailboxes(Some(self.account))
            .unwrap()
            .into_iter()
            .find(|mailbox| mailbox.remote == remote)
            .unwrap()
    }

    fn message(&self, mailbox: MailboxId, remote: &str) -> MessageId {
        self.shared
            .lock()
            .unwrap()
            .refs_by_remote(mailbox, &[remote.to_owned()])
            .unwrap()
            .first()
            .unwrap()
            .id
    }

    fn queue(&self, op: Op) {
        op.enqueue(&mut self.shared.lock().unwrap(), self.account, 1000)
            .unwrap();
    }
}

const FULL: Scope = Scope::Full {
    flag_check: false,
    force_fetch: false,
};
const RAW: &[u8] = b"Subject: test\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nhello\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=one.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAQID\r\n--x--\r\n";

fn folder(id: &str, name: &str, parent: Option<&str>, total: u32) -> RemoteFolder {
    RemoteFolder {
        id: id.to_owned(),
        parent: parent.map(str::to_owned),
        name: name.to_owned(),
        role: None,
        total,
        unread: total,
        subscribed: true,
        color: None,
        shared: false,
        rights: None,
    }
}

fn item(id: &str, date: i64) -> RemoteItem {
    RemoteItem {
        id: id.to_owned(),
        folders: vec![],
        thread: None,
        message_id: None,
        in_reply_to: vec![],
        references: vec![],
        subject: id.to_owned(),
        from: None,
        to: vec![],
        cc: vec![],
        date,
        size: 1,
        flags: MessageFlags::default(),
        keywords: vec![],
        has_attachments: Some(false),
        preview: None,
        focused: None,
        priority: None,
        unsubscribe_hint: None,
        list_id: None,
        follow_up: None,
    }
}

fn delta(items: Vec<RemoteItem>, state: &str, more: bool, reset: bool) -> Delta {
    Delta {
        upserted: items,
        removed: vec![],
        state: state.to_owned(),
        more,
        reset,
    }
}

pub(crate) struct NativeGrant(pub(crate) OAuthProvider, pub(crate) TokenPurpose);

impl Authorizer for NativeGrant {
    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected OAuth grants fail the test"
    )]
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        panic!("unexpected OAuth grant")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted OAuth token refresh"
    )]
    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        // A Graph account asks for a token of its own for the contacts, next
        // to the one for mail.
        let contacts = self.1 == TokenPurpose::Graph && purpose == TokenPurpose::GraphContacts;
        assert_eq!((provider, refresh_token), (&self.0, "refresh"));
        assert!(
            purpose == self.1 || contacts,
            "unexpected token purpose {purpose:?}"
        );
        Ok(Refreshed {
            token: Token {
                access_token: "access".into(),
                expires_at: i64::MAX,
            },
            refresh_token: None,
        })
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted OAuth token revocation"
    )]
    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        assert_eq!((provider, refresh_token), (&self.0, "refresh"));
        Ok(())
    }
}

#[test]
fn gmail_configuration_syncs_and_keeps_cached_attachments_across_deltas() {
    let fx = Fixture::new();
    let account = fx.account("ada@googlemail.com").id;
    fx.secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    let login = || Action::Connect {
        username: "ada@googlemail.com",
        bearer: "access",
    };
    let flags = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let metadata = || RemoteItem {
        has_attachments: None,
        ..item("gmail-message", 20)
    };
    let mut changed = metadata();
    changed.flags = flags;
    let script = Script::new([
        login(),
        login(),
        Action::Folders(vec![folder("INBOX", "Inbox", None, 1)]),
        Action::Delta("INBOX", None, delta(vec![metadata()], "100", false, false)),
        Action::Raw("gmail-message", RAW.to_vec()),
        login(),
        login(),
        Action::Folders(vec![folder("INBOX", "Inbox", None, 1)]),
        Action::Delta(
            "INBOX",
            Some("100"),
            delta(vec![changed], "120", false, false),
        ),
    ]);
    let mut services = fx.services();
    services.gmail = Box::new(script.clone());
    services.authorizer = Box::new(NativeGrant(OAuthProvider::Google, TokenPurpose::Mail));
    let engine = Engine::new(services, manual_sync(3));
    let events = engine.subscribe();
    let configure = || {
        engine.execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            secret: None,
        })
    };
    let wait_idle = || loop {
        match events.recv_blocking().unwrap() {
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            }) => break,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Failed(error),
                ..
            }) => panic!("{error:?}"),
            _ => {}
        }
    };
    configure().unwrap();
    wait_idle();
    let mailboxes = fx.storage.mailboxes(Some(account)).unwrap();
    let inbox = mailboxes.first().unwrap().mailbox.id;
    let messages = fx.storage.newest_refs(inbox, 1).unwrap();
    let message = messages.first().unwrap().id;
    let attachment_hits = |wanted| {
        fx.storage
            .search(
                fluxmail_proto::SearchScope::Mailbox(inbox),
                &SearchCriteria {
                    has_attachments: Some(wanted),
                    ..SearchCriteria::default()
                },
                None,
                10,
            )
            .unwrap()
            .into_iter()
            .map(|summary| summary.id)
            .collect::<Vec<_>>()
    };
    let current_flag = || fx.storage.summaries(&[message]).unwrap()[0].has_attachments;
    assert_eq!(current_flag(), None);
    assert!(attachment_hits(true).is_empty());
    assert!(attachment_hits(false).is_empty());
    let Response::MessageBody(body) = engine.query(Query::MessageBody { id: message }).unwrap()
    else {
        panic!("expected a Gmail message body");
    };
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(
            event,
            Event::MessagesUpserted(summaries) if summaries
                .iter()
                .any(|summary| summary.id == message && summary.has_attachments == Some(true))
        )
    }));
    assert_eq!(attachment_hits(true), [message]);
    assert!(attachment_hits(false).is_empty());
    let part = body.attachments.first().unwrap().part.clone();
    let attachment = Query::Attachment {
        message,
        part: part.clone(),
        range: None,
    };
    configure().unwrap();
    wait_idle();
    let updated = fx.storage.message_location(message).unwrap().unwrap();
    assert_eq!(updated.flags, flags);
    assert_eq!(updated.remote_id.as_deref(), Some("gmail-message"));
    assert_eq!(attachment_hits(true), [message]);
    let Response::Attachment(bytes) = engine.query(attachment).unwrap() else {
        panic!("expected a Gmail attachment");
    };
    assert_eq!(bytes.0, [1, 2, 3]);
    let ranged = Query::Attachment {
        message,
        part,
        range: Some((1, 1)),
    };
    assert_eq!(
        engine.query(ranged).unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(vec![2]))
    );
    script.assert_done();
}

#[test]
fn reset_resumes_at_checkpoint_and_keeps_matching_mime_and_dirty_flags() {
    let rig = Rig::new(Placement::Pending);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 3)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![item("keep", 30), item("dirty", 20), item("gone", 10)],
                "initial",
                false,
                false,
            ),
        ),
        Action::Delta(
            "in",
            Some("initial"),
            delta(vec![item("new", 40)], "next", true, true),
        ),
        Action::Delta(
            "in",
            Some("next"),
            delta(vec![item("keep", 30)], "final", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let keep = rig.message(inbox, "keep");
    let dirty = rig.message(inbox, "dirty");
    let gone = rig.message(inbox, "gone");
    rig.shared
        .lock()
        .unwrap()
        .set_message_body(keep, RAW.to_vec(), "cached".to_owned())
        .unwrap();
    let mut before = 0;
    rig.driver(&script)
        .sync(&rig.ctx(), &Scope::Only(vec![inbox]), &mut |_| {
            before += 1;
            if before == 1 {
                rig.shared
                    .lock()
                    .unwrap()
                    .set_flags(&[(dirty, crate::testing::seen())], true)
                    .unwrap();
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
        .unwrap();
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .message_location(gone)
            .unwrap()
            .is_some()
    );
    // A resumed round pushes the dirty flag, then must still preserve the
    // previously protected row from the reset's old candidate list.
    script
        .actions
        .lock()
        .unwrap()
        .push_front(Action::Flags(vec![(
            "dirty".to_owned(),
            crate::testing::seen(),
            vec![],
        )]));
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    let storage = rig.shared.lock().unwrap();
    assert_eq!(
        storage
            .mailbox(inbox)
            .unwrap()
            .unwrap()
            .sync_state
            .as_deref(),
        Some("final")
    );
    assert_eq!(storage.message_body(keep).unwrap().as_deref(), Some(RAW));
    assert!(storage.message_location(dirty).unwrap().unwrap().flags.seen);
    assert!(storage.message_location(gone).unwrap().is_none());
    script.assert_done();
}

#[test]
fn an_imported_message_is_stored_with_its_own_date() {
    let rig = Rig::new(Placement::Pending);
    let first = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 1_700_000_000)], "s1", false, false),
        ),
    ]);
    rig.run(&first, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    rig.shared
        .lock()
        .unwrap()
        .set_message_body(message, RAW.to_vec(), "text".to_owned())
        .unwrap();
    rig.queue(Op::Append {
        mailbox: inbox,
        items: vec![message],
        sources: Vec::new(),
    });
    let second = Script::new([
        Action::Append {
            folder: "in",
            raw: RAW.to_vec(),
            flags: MessageFlags::default(),
            received: Some(1_700_000_000),
            id: "stored",
        },
        Action::Delta("in", Some("s1"), delta(vec![], "s2", false, false)),
    ]);
    rig.run(&second, &Scope::Only(vec![inbox])).unwrap();
    second.assert_done();
}

#[test]
fn a_delta_publishes_only_final_rows_after_a_thread_merge_and_removal() {
    let rig = Rig::new(Placement::Direct);
    let named = |name: &str| RemoteItem {
        message_id: Some(format!("{name}@example.com")),
        has_attachments: None,
        ..item(name, 1)
    };
    let mut changed = named("changed");
    changed.flags.seen = true;
    changed.keywords.push("work".into());
    changed.has_attachments = Some(true);
    let mut bridge = item("bridge", 2);
    bridge.references = ["first", "changed", "gone"]
        .map(|name| format!("{name}@example.com"))
        .into();
    let mut page = delta(vec![changed, bridge], "next", false, false);
    page.removed.push("gone".into());
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 3)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![named("first"), named("changed"), named("gone")],
                "old",
                false,
                false,
            ),
        ),
        Action::Delta("in", Some("old"), page),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let events = rig.shared.subscribe();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    let rows = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::MessagesUpserted(rows) => Some(rows),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    let expected = rig
        .fixture
        .storage
        .summaries(&[rig.message(inbox, "changed"), rig.message(inbox, "bridge")])
        .unwrap();
    assert_eq!(rows, expected);
    let changed = rows.first().unwrap();
    assert!(changed.flags.seen);
    assert_eq!(changed.keywords, ["work"]);
    assert_eq!(changed.has_attachments, Some(true));
    assert_eq!(changed.thread, rows.last().unwrap().thread);
    script.assert_done();
}

#[test]
fn reconnect_between_normal_first_listing_pages_does_not_announce_old_mail() {
    let mut rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta("in", None, delta(vec![item("a", 2)], "next", true, false)),
        Action::Delta(
            "in",
            Some("next"),
            delta(vec![item("b", 1)], "listed", false, false),
        ),
        Action::Delta(
            "in",
            Some("listed"),
            delta(vec![item("new", 3)], "updated", false, false),
        ),
    ]);
    rig.driver(&script)
        .sync(&rig.ctx(), &FULL, &mut |_| {
            if rig
                .fixture
                .storage
                .mailboxes(Some(rig.account))
                .unwrap()
                .iter()
                .any(|m| m.sync_state.is_some())
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.restart();
    let events = rig.shared.subscribe();
    let drain = || std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    assert!(news(&drain()).is_empty());
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    assert_eq!(
        news(&drain()),
        [(rig.account, vec![rig.message(inbox, "new")])]
    );
    script.assert_done();
}

#[test]
fn backfill_during_reset_preserves_the_cursor_and_rediscovered_rows() {
    let mut rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 3)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("kept", 2), item("gone", 1)], "old", false, false),
        ),
        Action::Delta(
            "in",
            Some("old"),
            delta(vec![item("a", 4)], "cursor-start", true, true),
        ),
        Action::PageFailure(RemoteError::new(RemoteErrorKind::RateLimited, "quota")),
        Action::Backfill("in", "cursor-start", vec![item("kept", 2)], "cursor-next"),
        Action::Delta(
            "in",
            Some("cursor-next"),
            delta(vec![item("b", 3)], "cursor-done", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let kept = rig.message(inbox, "kept");
    let gone = rig.message(inbox, "gone");
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![inbox])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::RateLimited)
    );
    rig.driver(&script)
        .serve(
            &rig.ctx(),
            &Request::Older {
                mailbox: inbox,
                count: 1,
            },
        )
        .unwrap();
    rig.restart();
    let events = rig.shared.subscribe();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    assert_eq!(rig.message(inbox, "kept"), kept);
    assert!(
        rig.fixture
            .storage
            .message_location(gone)
            .unwrap()
            .is_none()
    );
    assert!(!rig.mailbox("in").has_older);
    assert!(news(&std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>()).is_empty());
    script.assert_done();
}

#[test]
fn first_page_and_backfill_keep_successful_items_when_a_later_read_fails() {
    let mut rig = Rig::new(Placement::Direct);
    let limited = || Action::PageFailure(RemoteError::new(RemoteErrorKind::RateLimited, "quota"));
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 4)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", 4)], "cursor-first", true, false),
        ),
        limited(),
        Action::Delta(
            "in",
            Some("cursor-first"),
            delta(vec![item("second", 3)], "cursor-old", false, false),
        ),
        Action::Backfill("in", "cursor-old", vec![item("third", 2)], "cursor-last"),
        limited(),
        Action::Backfill("in", "cursor-last", vec![item("last", 1)], "cursor-done"),
    ]);
    assert!(
        matches!(rig.run(&script, &FULL), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::RateLimited)
    );
    let inbox = rig.mailbox("in").mailbox.id;
    let first = rig.message(inbox, "first");
    rig.restart();
    let events = rig.shared.subscribe();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    assert_eq!(rig.message(inbox, "first"), first);
    assert!(news(&std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>()).is_empty());
    let older = Request::Older {
        mailbox: inbox,
        count: 2,
    };
    assert!(
        matches!(rig.driver(&script).serve(&rig.ctx(), &older), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::RateLimited)
    );
    let third = rig.message(inbox, "third");
    rig.restart();
    rig.driver(&script).serve(&rig.ctx(), &older).unwrap();
    assert_eq!(rig.message(inbox, "third"), third);
    assert!(!rig.mailbox("in").has_older);
    script.assert_done();
}

#[test]
fn foreground_folder_gets_a_page_before_background_folders() {
    let rig = Rig::new(Placement::Direct);
    rig.shared
        .prefer_scope(MessageScope::Role(MailboxRole::Inbox));
    let script = Script::new([
        Action::Folders(vec![
            folder("a", "Archive", None, 1),
            folder("i", "Inbox", None, 1),
        ]),
        Action::Delta(
            "i",
            None,
            delta(vec![item("visible", 2)], "inbox", false, false),
        ),
        Action::Delta(
            "a",
            None,
            delta(vec![item("archived", 1)], "archive", false, false),
        ),
        Action::PageFailure(RemoteError::new(RemoteErrorKind::Paced, "wait")),
        Action::Delta(
            "a",
            Some("archive"),
            delta(vec![item("remaining", 0)], "done", false, false),
        ),
    ]);
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    assert!(
        matches!(driver.sync(&ctx, &FULL, &mut |_| ControlFlow::Continue(())), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Paced)
    );
    driver
        .sync(&ctx, &FULL, &mut |_| ControlFlow::Continue(()))
        .unwrap();
    script.assert_done();
}

#[test]
fn checkpoint_backfill_ignores_search_and_survives_reconnect_and_history() {
    let mut rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        subject: Some("last".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 5)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![item("a", 30), item("z", 30), item("d", 30)],
                "cursor-start",
                false,
                false,
            ),
        ),
        Action::Search("in", criteria.clone(), vec![item("last", 1)]),
        Action::Backfill("in", "cursor-start", vec![item("next", 30)], "cursor-next"),
        Action::Delta(
            "in",
            Some("cursor-next"),
            delta(vec![], "cursor-history", false, false),
        ),
        Action::Backfill("in", "cursor-history", vec![item("last", 1)], "cursor-done"),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let older = Request::Older {
        mailbox: inbox,
        count: 1,
    };
    {
        let mut driver = rig.driver(&script);
        let ctx = rig.ctx();
        let found = driver
            .serve(
                &ctx,
                &Request::Search {
                    mailboxes: vec![inbox],
                    criteria,
                    limit: 1,
                },
            )
            .unwrap()
            .hits()
            .map(|(found, _)| found)
            .unwrap();
        assert_eq!(found.first().unwrap().subject, "last");
        let mut fetched = false;
        driver
            .sync(&ctx, &Scope::Only(vec![inbox]), &mut |driver| {
                if !fetched {
                    driver.serve(&ctx, &older).unwrap();
                    fetched = true;
                }
                ControlFlow::Continue(())
            })
            .unwrap();
    }
    let next = rig.message(inbox, "next");
    let last = rig.message(inbox, "last");
    rig.restart();
    let mut driver = rig.driver(&script);
    driver.serve(&rig.ctx(), &older).unwrap();
    assert!(!rig.mailbox("in").has_older);
    assert_eq!(rig.message(inbox, "next"), next);
    assert_eq!(rig.message(inbox, "last"), last);
    driver.serve(&rig.ctx(), &older).unwrap();
    script.assert_done();
}

#[test]
fn search_older_and_mime_parts_are_available_through_store_requests() {
    let rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        subject: Some("hit".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("root", "Inbox", None, 2),
            folder("child", "Work", Some("root"), 0),
        ]),
        Action::Delta(
            "root",
            None,
            delta(vec![item("new", 30)], "i", false, false),
        ),
        Action::Delta("child", None, delta(vec![], "c", false, false)),
        Action::Older("root", "new", vec![item("old", 20)]),
        Action::Search("root", criteria.clone(), vec![item("hit", 10)]),
        Action::Raw("hit", RAW.to_vec()),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("root").mailbox;
    assert_eq!(inbox.role, MailboxRole::Inbox);
    assert_eq!(rig.mailbox("child").mailbox.path, ["Inbox", "Work"]);
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    driver
        .serve(
            &ctx,
            &Request::Older {
                mailbox: inbox.id,
                count: 3,
            },
        )
        .unwrap();
    assert!(!rig.mailbox("root").has_older);
    let old = rig.message(inbox.id, "old");
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .message_location(old)
            .unwrap()
            .is_some()
    );
    let found = driver
        .serve(
            &ctx,
            &Request::Search {
                mailboxes: vec![inbox.id],
                criteria,
                limit: 3,
            },
        )
        .unwrap()
        .hits()
        .map(|(found, _)| found)
        .unwrap();
    let hit = found.first().unwrap().id;
    let location = rig
        .shared
        .lock()
        .unwrap()
        .message_location(hit)
        .unwrap()
        .unwrap();
    let body = driver
        .serve(
            &ctx,
            &Request::Body {
                id: hit,
                location: location.clone(),
            },
        )
        .unwrap()
        .body()
        .unwrap();
    let part = body.attachments.first().unwrap().part.clone();
    assert_eq!(part, PartId("2".to_owned()));
    let request = Request::Part {
        id: hit,
        location,
        part,
    };
    let reply = crate::driver::stored_reply(&*rig.shared.lock().unwrap(), &request)
        .unwrap()
        .unwrap();
    assert_eq!(reply.part().unwrap(), [1, 2, 3]);
    assert!(
        matches!(driver.serve(&ctx, &Request::Quota), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unsupported)
    );
    script.assert_done();
}

/// A conversation member, listed in `folders`.
fn member(id: &str, date: i64, thread: &str, folders: &[&str]) -> RemoteItem {
    RemoteItem {
        thread: Some(thread.to_owned()),
        folders: folders.iter().map(|folder| (*folder).to_owned()).collect(),
        ..item(id, date)
    }
}

#[test]
fn a_conversation_is_completed_with_the_members_the_server_lists_in_stored_folders() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![
            folder("root", "Inbox", None, 1),
            folder("child", "Work", Some("root"), 0),
        ]),
        Action::Delta(
            "root",
            None,
            delta(vec![member("first", 30, "T", &[])], "i", false, false),
        ),
        Action::Delta("child", None, delta(vec![], "c", false, false)),
        Action::Thread(
            "T",
            Ok(vec![
                member("first", 30, "T", &["root"]),
                member("reply", 40, "T", &["root"]),
                member("filed", 50, "T", &["child", "all-mail"]),
                member("elsewhere", 60, "T", &["all-mail"]),
            ]),
        ),
        Action::Thread(
            "T",
            Err(RemoteError::new(RemoteErrorKind::Unsupported, "no")),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("root").mailbox;
    let work = rig.mailbox("child").mailbox;
    let first = rig.message(inbox.id, "first");
    let links = rig
        .shared
        .lock()
        .unwrap()
        .message_links(first)
        .unwrap()
        .unwrap();
    assert_eq!(links.server_thread.as_deref(), Some("T"));
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    let request = Request::Thread {
        links: vec![links.clone(), links],
    };
    assert!(matches!(driver.serve(&ctx, &request).unwrap(), Reply::Done));
    let has = |mailbox: MailboxId, remote: &str| {
        !rig.shared
            .lock()
            .unwrap()
            .refs_by_remote(mailbox, &[remote.to_owned()])
            .unwrap()
            .is_empty()
    };
    // Each member lands in the stored folders it is listed in, once.
    assert!(has(inbox.id, "first") && has(inbox.id, "reply"));
    assert!(has(work.id, "filed"));
    assert!(!has(inbox.id, "filed") && !has(work.id, "reply"));
    assert!(!has(inbox.id, "elsewhere") && !has(work.id, "elsewhere"));
    assert_eq!(
        rig.shared
            .lock()
            .unwrap()
            .refs_by_remote(inbox.id, &["first".to_owned()])
            .unwrap()
            .len(),
        1
    );
    // A server that cannot list a conversation refuses.
    let refused = driver.serve(&ctx, &request).unwrap_err();
    assert!(matches!(
        refused,
        Error::Remote(error) if error.kind == RemoteErrorKind::Unsupported
    ));
    script.assert_done();
}

#[test]
fn graph_settles_copy_and_a_refused_move_restores_original() {
    let rig = Rig::new(Placement::Pending);
    let script = Script::new([
        Action::Folders(vec![
            folder("from", "Inbox", None, 2),
            folder("to", "Other", None, 0),
        ]),
        Action::Delta(
            "from",
            None,
            delta(vec![item("a", 20), item("b", 10)], "f", false, false),
        ),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
        Action::Copy("a", "to", Ok("server-copy")),
        Action::Move(
            "b",
            "from",
            "to",
            Err(RemoteError::new(RemoteErrorKind::Protocol, "read only")),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let a = rig.message(from, "a");
    let b = rig.message(from, "b");
    let (copied, moving, copy_id) = {
        let mut storage = rig.shared.lock().unwrap();
        let copied = Origin::of(a, &storage.message_location(a).unwrap().unwrap());
        let moving = Origin::of(b, &storage.message_location(b).unwrap().unwrap());
        let copy_id = storage
            .copy_messages(&[a], to, true)
            .unwrap()
            .first()
            .unwrap()
            .1
            .id;
        storage.move_messages(&[b], to, true).unwrap();
        (copied, moving, copy_id)
    };
    rig.queue(Op::Copy {
        to,
        items: vec![ops::Copied::new(copied, copy_id)],
    });
    rig.queue(Op::Move {
        items: vec![moving],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: true,
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Protocol)
    );
    assert_eq!(rig.message(to, "server-copy"), copy_id);
    assert_eq!(rig.message(from, "b"), b);
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .queued_ops(rig.account)
            .unwrap()
            .is_empty()
    );
    script.assert_done();
}

#[test]
fn graph_copy_with_lost_response_is_never_replayed_after_restart() {
    let mut rig = Rig::new(Placement::Pending);
    let script = Script::new([
        Action::Folders(vec![
            folder("from", "Inbox", None, 3),
            folder("to", "Other", None, 0),
        ]),
        Action::Delta(
            "from",
            None,
            delta(
                vec![item("lost", 30), item("other", 20), item("move", 10)],
                "f",
                false,
                false,
            ),
        ),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
        Action::Copy(
            "lost",
            "to",
            Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "response lost",
            )),
        ),
        Action::Copy("other", "to", Ok("confirmed")),
        Action::Move("move", "from", "to", Ok("moved")),
        Action::Delta(
            "to",
            Some("t"),
            delta(vec![item("committed", 30)], "updated", false, false),
        ),
        Action::Raw("committed", RAW.to_vec()),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let source = rig.message(from, "lost");
    let other = rig.message(from, "other");
    let moving = rig.message(from, "move");
    let (copies, provisional, moved) = {
        let mut storage = rig.shared.lock().unwrap();
        let copies = storage
            .copy_messages(&[other, source], to, true)
            .unwrap()
            .into_iter()
            .map(|(id, summary)| {
                let origin = Origin::of(id, &storage.message_location(id).unwrap().unwrap());
                ops::Copied::new(origin, summary.id)
            })
            .collect::<Vec<_>>();
        let provisional = copies.last().unwrap().copy;
        let moved = Origin::of(moving, &storage.message_location(moving).unwrap().unwrap());
        storage.move_messages(&[moving], to, true).unwrap();
        (copies, provisional, moved)
    };
    rig.queue(Op::Copy { to, items: copies });
    rig.queue(Op::Move {
        items: vec![moved],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: true,
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
    );
    {
        let storage = rig.shared.lock().unwrap();
        let queue = storage.queued_ops(rig.account).unwrap();
        let copy = queue.first().and_then(Op::decode).unwrap();
        assert!(
            matches!(copy, Op::Copy { items, .. } if items.last().unwrap().phase == ops::CopyPhase::Started)
        );
    }

    rig.restart();
    let error = rig.run(&script, &Scope::Only(vec![to])).unwrap_err();
    assert!(matches!(error, Error::CopyOutcomeUnknown(id) if id == source));
    assert_eq!(
        fluxmail_proto::Failure::from(error).kind,
        fluxmail_proto::FailureKind::Conflict
    );
    let committed = rig.message(to, "committed");
    assert_eq!(rig.message(to, "moved"), moving);
    {
        let storage = rig.shared.lock().unwrap();
        assert!(storage.message_location(provisional).unwrap().is_none());
        assert!(!ops::busy(&*storage, rig.account).unwrap().contains(&source));
        let queue = storage.queued_ops(rig.account).unwrap();
        let entry = queue.first().unwrap();
        assert!(
            entry
                .failure
                .as_deref()
                .unwrap()
                .contains("may have copied")
        );
        assert!(
            matches!(Op::decode(entry), Some(Op::Copy { items, .. }) if items.len() == 1 && items.first().unwrap().phase == ops::CopyPhase::Uncertain)
        );
    }
    rig.restart();
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::CopyOutcomeUnknown(id)) if id == source)
    );
    let location = rig
        .shared
        .lock()
        .unwrap()
        .message_location(committed)
        .unwrap()
        .unwrap();
    let raw = rig
        .driver(&script)
        .serve(
            &rig.ctx(),
            &Request::Source {
                id: committed,
                location,
            },
        )
        .unwrap()
        .source()
        .unwrap();
    assert_eq!(raw, RAW);
    script.assert_done();
}

#[test]
fn object_expunge_reuses_its_durable_snapshot_after_reconnect() {
    let rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        before: Some(1000),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("known", 20)], "f", false, false),
        ),
        Action::Search("in", criteria, vec![item("old", 10)]),
        Action::Destroy(
            vec!["known", "old"],
            Err(RemoteError::new(RemoteErrorKind::Unreachable, "offline")),
        ),
        Action::Destroy(vec!["known", "old"], Ok(())),
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("late", 1010)], "new", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.queue(Op::StoreExpunge {
        mailbox: inbox,
        known: vec!["known".to_owned()],
        snapshot: None,
    });
    rig.shared.lock().unwrap().clear_mailbox(inbox).unwrap();
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
    );
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    let late = rig.message(inbox, "late");
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .message_location(late)
            .unwrap()
            .is_some()
    );
    script.assert_done();
}

#[test]
fn object_mark_read_marks_what_the_server_lists_and_what_was_unread_here() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("known", 20)], "f", false, false),
        ),
        // The server dates `known` after the command (its clock runs ahead),
        // so only the id the op kept brings it in.
        Action::Unread("in", 1000, Ok(vec!["never-downloaded"])),
        Action::MarkRead(vec!["known", "never-downloaded"], Ok(())),
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", Some("f"), delta(vec![], "g", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.queue(Op::StoreMarkRead {
        mailbox: inbox,
        known: vec!["known".to_owned()],
    });
    rig.run(&script, &FULL).unwrap();
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .queued_ops(rig.account)
            .unwrap()
            .is_empty()
    );
    script.assert_done();
}

#[test]
fn a_failed_object_mark_read_stays_queued_and_lists_again_on_retry() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", None, delta(vec![], "f", false, false)),
        Action::Unread("in", 1000, Ok(vec!["a", "b"])),
        Action::MarkRead(
            vec!["a", "b"],
            Err(RemoteError::new(RemoteErrorKind::Unreachable, "offline")),
        ),
        // What the first try did mark is no longer unread.
        Action::Unread("in", 1000, Ok(vec!["b"])),
        Action::MarkRead(vec!["b"], Ok(())),
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", Some("f"), delta(vec![], "g", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.queue(Op::StoreMarkRead {
        mailbox: inbox,
        known: Vec::new(),
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
    );
    assert_eq!(
        rig.shared
            .lock()
            .unwrap()
            .queued_ops(rig.account)
            .unwrap()
            .len(),
        1
    );
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
}

#[test]
fn jmap_event_source_requests_a_full_sync_and_shutdown_interrupts_the_wait() {
    use fluxmail_proto::{Auth, JmapSettings, ServerSettings};

    let fixture = Fixture::new();
    let account = fixture.configured_account("ada@example.com").id;
    fixture
        .storage
        .clone()
        .set_account_settings(
            account,
            &ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.com/.well-known/jmap".to_owned(),
                username: "ada@example.com".to_owned(),
                auth: Auth::Password,
                account_id: None,
            }),
        )
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (cancel_tx, cancel_rx) = mpsc::sync_channel(1);
    let (closed_tx, closed_rx) = mpsc::sync_channel(1);
    let mut script = Script::new([
        Action::Changed,
        Action::Wait {
            entered: entered_tx,
            cancelled: cancel_rx,
        },
        Action::Closed(closed_tx),
    ]);
    script.features.push = true;
    script.cancel = Some(Arc::new(Cancel(cancel_tx)));
    let mut services = fixture.services();
    services.jmap = Box::new(script.clone());
    let shared = Arc::new(Shared::new(services, manual_sync(3)));
    let (inbox, signals) = shared.attach_worker(account);
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    let mut driver = crate::driver::connect(&ctx).unwrap();
    let listen = driver.listener().unwrap();
    driver.hang_up();
    assert!(crate::idle::start(&shared, account, &signals, listen));
    let timeout = Duration::from_secs(3);
    assert!(matches!(
        inbox.recv_timeout(timeout).unwrap(),
        crate::shared::Control::Sync
    ));
    entered_rx.recv_timeout(timeout).unwrap();
    signals.stop();
    closed_rx.recv_timeout(timeout).unwrap();
    script.assert_done();
}

/// Grants Google tokens, naming the purpose each was asked for.
struct PurposeGrant(Arc<Mutex<Vec<TokenPurpose>>>);

impl Authorizer for PurposeGrant {
    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected OAuth grants fail the test"
    )]
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        panic!("unexpected OAuth grant")
    }

    fn refresh(
        &self,
        _: &OAuthProvider,
        purpose: TokenPurpose,
        _: &str,
    ) -> Result<Refreshed, AuthError> {
        self.0.lock().unwrap().push(purpose);
        Ok(Refreshed {
            token: Token {
                access_token: format!("access-{purpose:?}"),
                expires_at: i64::MAX,
            },
            refresh_token: None,
        })
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

fn gmail_pubsub_settings() -> ServerSettings {
    ServerSettings::Gmail(fluxmail_proto::GmailSettings {
        pubsub: Some(fluxmail_proto::GmailPubSub {
            topic: "projects/p/topics/mail".to_owned(),
            subscription: "projects/p/subscriptions/mail-pull".to_owned(),
        }),
    })
}

/// A shared engine core over a Gmail account with `settings`, served by
/// `script`; the purposes of the tokens asked for are recorded.
fn gmail_shared(
    settings: &ServerSettings,
    script: &Script,
) -> (Arc<Shared>, AccountId, Arc<Mutex<Vec<TokenPurpose>>>) {
    let fixture = Fixture::new();
    let account = fixture.account("ada@example.com").id;
    fixture
        .secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    fixture
        .storage
        .clone()
        .set_account_settings(account, settings)
        .unwrap();
    let purposes = Arc::new(Mutex::new(Vec::new()));
    let mut services = fixture.services();
    services.gmail = Box::new(script.clone());
    services.authorizer = Box::new(PurposeGrant(Arc::clone(&purposes)));
    (
        Arc::new(Shared::new(services, manual_sync(3))),
        account,
        purposes,
    )
}

#[test]
fn a_gmail_pubsub_account_listens_over_a_session_with_the_pubsub_grant() {
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (cancel_tx, cancel_rx) = mpsc::sync_channel(1);
    let (closed_tx, closed_rx) = mpsc::sync_channel(1);
    let mut script = Script::new([
        Action::Changed,
        Action::Wait {
            entered: entered_tx,
            cancelled: cancel_rx,
        },
        Action::Closed(closed_tx),
    ])
    .with_features(StoreFeatures {
        push: true,
        ..StoreFeatures::default()
    });
    script.cancel = Some(Arc::new(Cancel(cancel_tx)));
    let (shared, account, purposes) = gmail_shared(&gmail_pubsub_settings(), &script);
    let (inbox, signals) = shared.attach_worker(account);
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    let mut driver = crate::driver::connect(&ctx).unwrap();
    let listen = driver.listener().unwrap();
    driver.hang_up();
    assert!(crate::idle::start(&shared, account, &signals, listen));
    let timeout = Duration::from_secs(3);
    assert!(matches!(
        inbox.recv_timeout(timeout).unwrap(),
        crate::shared::Control::Sync
    ));
    entered_rx.recv_timeout(timeout).unwrap();
    signals.stop();
    closed_rx.recv_timeout(timeout).unwrap();
    script.assert_done();
    let topic = "projects/p/topics/mail".to_owned();
    let subscription = "projects/p/subscriptions/mail-pull".to_owned();
    // The worker syncs over the mail grant: only the listener, which pulls
    // the subscription, asks for the Pub/Sub permission.
    assert_eq!(
        script.pubsubs(),
        [
            (
                topic.clone(),
                subscription.clone(),
                "access-Mail".to_owned()
            ),
            (topic, subscription, "access-GmailPubSub".to_owned()),
        ]
    );
    assert_eq!(
        *purposes.lock().unwrap(),
        [TokenPurpose::Mail, TokenPurpose::GmailPubSub]
    );
}

#[test]
fn a_gmail_account_without_a_subscription_polls() {
    let script = Script::new([]).with_features(StoreFeatures {
        push: true,
        ..StoreFeatures::default()
    });
    let settings = ServerSettings::Gmail(fluxmail_proto::GmailSettings::default());
    let (shared, account, _) = gmail_shared(&settings, &script);
    let (_inbox, signals) = shared.attach_worker(account);
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    let driver = crate::driver::connect(&ctx).unwrap();
    assert!(driver.listener().is_none());
    assert!(script.pubsubs().is_empty());
    assert_eq!(script.connects(), 1);
}

#[test]
fn quota_enabled_session_returns_server_limits() {
    let rig = Rig::new(Placement::Direct);
    let quota = Quota {
        root: "account".to_owned(),
        resource: fluxmail_proto::QuotaResource::Storage,
        used: 20,
        limit: Some(100),
    };
    let mut script = Script::new([Action::Quotas(vec![quota.clone()])]);
    script.features.quota = true;
    let quotas = rig
        .driver(&script)
        .serve(&rig.ctx(), &Request::Quota)
        .unwrap()
        .quotas()
        .unwrap();
    assert_eq!(quotas, [quota]);
    script.assert_done();
}

#[test]
fn jmap_copy_has_its_final_id_and_permanent_delete_removes_both_memberships() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            folder("other", "Other", None, 0),
        ]),
        Action::Delta("in", None, delta(vec![item("mail", 20)], "i", false, false)),
        Action::Delta("other", None, delta(vec![], "o", false, false)),
        Action::Copy("mail", "other", Ok("mail")),
        Action::Destroy(vec!["mail"], Ok(())),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("in").mailbox.id;
    let to = rig.mailbox("other").mailbox.id;
    let id = rig.message(from, "mail");
    let (origin, copy) = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(id, &storage.message_location(id).unwrap().unwrap());
        let copies = storage.copy_messages(&[id], to, false).unwrap();
        (origin, copies.first().unwrap().1.id)
    };
    rig.queue(Op::Copy {
        to,
        items: vec![ops::Copied::new(origin.clone(), copy)],
    });
    assert_eq!(rig.message(to, "mail"), copy);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    assert_eq!(rig.message(to, "mail"), copy);
    rig.queue(Op::Delete {
        items: vec![origin],
    });
    rig.shared.lock().unwrap().delete_messages(&[id]).unwrap();
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .message_location(copy)
            .unwrap()
            .is_none()
    );
    script.assert_done();
}

fn news(events: &[Event]) -> Vec<(AccountId, Vec<MessageId>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::NewMail {
                account, messages, ..
            } => Some((*account, messages.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn new_mail_names_unread_items_that_arrive_after_a_folders_first_listing_only() {
    let rig = Rig::new(Placement::Pending);
    let events = rig.shared.subscribe();
    let drain = || std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    let mut read = item("read", 40);
    read.flags.seen = true;
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            folder("other", "Other", None, 1),
        ]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", 10)], "i1", false, false),
        ),
        Action::Delta(
            "other",
            None,
            delta(vec![item("o1", 10)], "o1", false, false),
        ),
        Action::Delta(
            "in",
            Some("i1"),
            delta(vec![item("fresh", 20), read], "i2", false, false),
        ),
        Action::Delta(
            "other",
            Some("o1"),
            delta(vec![item("o2", 20)], "o2", false, false),
        ),
        Action::Delta(
            "in",
            Some("i2"),
            delta(vec![item("reborn", 30)], "r1", true, true),
        ),
        Action::Delta(
            "in",
            Some("r1"),
            delta(vec![item("rebuilt", 40)], "r2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    assert!(news(&drain()).is_empty(), "a first listing brings no news");
    let inbox = rig.mailbox("in").mailbox;
    assert_eq!(inbox.role, MailboxRole::Inbox);
    let other = rig.mailbox("other").mailbox.id;

    rig.run(&script, &Scope::Only(vec![inbox.id])).unwrap();
    let round = drain();
    let fresh = rig.message(inbox.id, "fresh");
    assert_eq!(news(&round), [(rig.account, vec![fresh])]);
    let upserted = round.iter().position(
        |event| matches!(event, Event::MessagesUpserted(rows) if rows.iter().any(|row| row.id == fresh)),
    );
    let announced = round
        .iter()
        .position(|event| matches!(event, Event::NewMail { .. }));
    assert!(upserted < announced, "{round:?}");

    rig.run(&script, &Scope::Only(vec![other])).unwrap();
    assert!(news(&drain()).is_empty(), "only an inbox has news");

    rig.run(&script, &Scope::Only(vec![inbox.id])).unwrap();
    assert!(news(&drain()).is_empty(), "a rebuilt folder has no news");
    script.assert_done();
}

/// A started engine over a Gmail or Graph account that `script` serves.
fn started(
    settings: ServerSettings,
    script: &Script,
) -> (Fixture, Engine, async_channel::Receiver<Event>, AccountId) {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let gmail = matches!(settings, ServerSettings::Gmail(_));
    let (provider, purpose, refresh) = if gmail {
        (OAuthProvider::Google, TokenPurpose::Mail, "google\nrefresh")
    } else {
        (
            OAuthProvider::Microsoft,
            TokenPurpose::Graph,
            "microsoft\nrefresh",
        )
    };
    fx.secrets
        .set(SecretSlot::OAuthRefresh(account), refresh)
        .unwrap();
    let mut services = fx.services();
    if gmail {
        services.gmail = Box::new(script.clone());
    } else {
        services.graph = Box::new(script.clone());
    }
    services.authorizer = Box::new(NativeGrant(provider, purpose));
    let engine = Engine::new(services, manual_sync(3));
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings,
            secret: None,
        })
        .unwrap();
    loop {
        match events.recv_blocking().unwrap() {
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle,
                ..
            }) => break,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Failed(error),
                ..
            }) => panic!("{error:?}"),
            _ => {}
        }
    }
    (fx, engine, events, account)
}

fn remote_mailbox(fx: &Fixture, account: AccountId, remote: &str) -> MailboxId {
    fx.storage
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|stored| stored.remote == remote)
        .unwrap()
        .mailbox
        .id
}

fn remote_message(fx: &Fixture, mailbox: MailboxId, remote: &str) -> Option<MessageId> {
    fx.storage
        .refs_by_remote(mailbox, &[remote.to_owned()])
        .unwrap()
        .first()
        .map(|stored| stored.id)
}

#[test]
fn subscriptions_and_quota_are_refused_up_front_for_gmail_and_graph() {
    for settings in [
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        ServerSettings::Graph(GraphSettings::default()),
    ] {
        let script = Script::new([
            Action::Folders(vec![
                folder("in", "Inbox", None, 0),
                folder("work", "Work", None, 0),
            ]),
            Action::Delta("in", None, delta(vec![], "i", false, false)),
            Action::Delta("work", None, delta(vec![], "w", false, false)),
        ]);
        let (fx, engine, events, account) = started(settings, &script);
        let work = remote_mailbox(&fx, account, "work");
        let connects = script.connects();
        while events.try_recv().is_ok() {}

        let refused = engine
            .execute(Command::SetSubscribed {
                id: work,
                subscribed: false,
            })
            .unwrap_err();
        assert_eq!(Failure::from(refused).kind, FailureKind::Unsupported);
        let refused = engine.query(Query::Quota { account }).unwrap_err();
        assert_eq!(Failure::from(refused).kind, FailureKind::Unsupported);

        assert!(
            fx.storage
                .mailbox(work)
                .unwrap()
                .unwrap()
                .mailbox
                .subscribed
        );
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
        assert_eq!(script.connects(), connects, "nothing asked the server");
        assert!(events.try_recv().is_err(), "nothing changed");
        script.assert_done();
    }
}

#[test]
fn deleting_a_gmail_label_files_its_only_messages_under_all_mail() {
    let all = RemoteFolder {
        role: Some(MailboxRole::All),
        ..folder("all", "All Mail", None, 1)
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            all,
            folder("work", "Work", None, 2),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta(
            "all",
            None,
            delta(vec![item("both", 20)], "a", false, false),
        ),
        Action::Delta(
            "work",
            None,
            delta(vec![item("only", 30), item("both", 20)], "w", false, false),
        ),
        Action::DeleteFolder("work"),
    ]);
    let (fx, engine, events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let work = remote_mailbox(&fx, account, "work");
    let all = remote_mailbox(&fx, account, "all");
    let only = remote_message(&fx, work, "only").unwrap();
    let both_in_label = remote_message(&fx, work, "both").unwrap();
    let both_in_all = remote_message(&fx, all, "both").unwrap();

    engine.execute(Command::DeleteMailbox { id: work }).unwrap();
    loop {
        if let Event::PendingOperationsChanged { operations, .. } = events.recv_blocking().unwrap()
            && operations.is_empty()
        {
            break;
        }
    }

    assert!(fx.storage.mailbox(work).unwrap().is_none());
    let kept = fx.storage.message_location(only).unwrap().unwrap();
    assert_eq!(kept.mailbox, all);
    assert_eq!(kept.remote_id.as_deref(), Some("only"));
    assert!(
        fx.storage
            .message_location(both_in_label)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fx.storage
            .message_location(both_in_all)
            .unwrap()
            .unwrap()
            .mailbox,
        all
    );
    script.assert_done();
}

#[test]
fn a_servers_excerpts_follow_their_messages_and_unknown_ones_are_dropped() {
    let rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        text: Some("invoice".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 30), item("b", 20)], "s", false, false),
        ),
        Action::Hits(
            "in",
            criteria.clone(),
            vec![item("a", 30), item("c", 10)],
            vec![
                ("a", "<mark>Invoice</mark> &lt;due&gt;"),
                ("c", "an <mark>invoice</mark>"),
                // Not among the items: nothing here to attach it to.
                ("ghost", "<mark>invoice</mark>"),
            ],
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let a = rig.message(inbox, "a");

    let (found, snippets) = rig
        .driver(&script)
        .serve(
            &rig.ctx(),
            &Request::Search {
                mailboxes: vec![inbox],
                criteria,
                limit: 10,
            },
        )
        .unwrap()
        .hits()
        .unwrap();
    // "c" was never listed by the sync: the search stores it, and its
    // excerpt goes with it.
    let c = rig.message(inbox, "c");
    assert_eq!(
        found.iter().map(|message| message.id).collect::<Vec<_>>(),
        [a, c]
    );
    assert_eq!(
        snippets,
        [
            SearchSnippet {
                message: a,
                text: "<mark>Invoice</mark> &lt;due&gt;".to_owned()
            },
            SearchSnippet {
                message: c,
                text: "an <mark>invoice</mark>".to_owned()
            },
        ]
    );
    script.assert_done();
}

fn server_identity(remote_id: &str, name: &str, address: &str) -> ServerIdentity {
    ServerIdentity {
        remote_id: remote_id.to_owned(),
        name: name.to_owned(),
        address: fluxmail_proto::EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default: false,
    }
}

#[test]
fn a_full_sync_mirrors_the_identities_the_server_lists() {
    let rig = Rig::new(Placement::Direct);
    let identities = || {
        rig.shared
            .lock()
            .unwrap()
            .identities(Some(rig.account))
            .unwrap()
    };
    // The identity the account was made with.
    rig.shared
        .lock()
        .unwrap()
        .insert_identity(
            rig.account,
            &fluxmail_proto::IdentityFields {
                name: String::new(),
                address: fluxmail_proto::EmailAddress::parse("ada@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                signature_position: fluxmail_proto::SignaturePosition::default(),
            },
        )
        .unwrap();
    let local = identities();
    assert_eq!(local.len(), 1);

    let alias = ServerIdentity {
        reply_to: Some(fluxmail_proto::EmailAddress::parse("replies@example.org").unwrap()),
        signature: "-- Ada".to_owned(),
        signature_html: Some("<b>Ada</b>".to_owned()),
        ..server_identity("s2", "Ada Alias", "alias@example.com")
    };
    let first = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        // The same address as the identity made here: adopted, not doubled.
        Action::Identities(vec![
            server_identity("s1", "Ada Lovelace", "ADA@example.com"),
            alias.clone(),
        ]),
        Action::Delta("in", None, delta(vec![], "s", false, false)),
    ]);
    rig.run(&first, &FULL).unwrap();
    first.assert_done();

    let mirrored = identities();
    assert_eq!(mirrored.len(), 2);
    let adopted = mirrored
        .iter()
        .find(|identity| identity.remote_id.as_deref() == Some("s1"))
        .unwrap();
    assert_eq!(adopted.id, local[0].id);
    assert_eq!(adopted.name, "Ada Lovelace");
    assert!(adopted.is_default, "the account keeps its default");
    let added = mirrored
        .iter()
        .find(|identity| identity.remote_id.as_deref() == Some("s2"))
        .unwrap();
    assert_eq!(added.name, "Ada Alias");
    assert_eq!(added.address.as_str(), "alias@example.com");
    assert_eq!(
        added.reply_to.as_ref().map(|address| address.as_str()),
        Some("replies@example.org")
    );
    assert_eq!(added.signature, "-- Ada");
    assert_eq!(added.signature_html.as_deref(), Some("<b>Ada</b>"));
    assert!(!added.is_default);

    // One that left the server is removed.
    let second = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Identities(vec![ServerIdentity {
            name: "Renamed".to_owned(),
            ..alias
        }]),
        Action::Delta("in", Some("s"), delta(vec![], "s", false, false)),
    ]);
    rig.run(&second, &FULL).unwrap();
    second.assert_done();
    let after = identities();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].remote_id.as_deref(), Some("s2"));
    assert_eq!(after[0].name, "Renamed");
    assert!(after[0].is_default, "the default passes to the one left");

    // A server that lists none, or cannot list, changes nothing.
    for listed in [Some(Vec::new()), None] {
        let script = Script::new(
            [Action::Folders(vec![folder("in", "Inbox", None, 0)])]
                .into_iter()
                .chain(listed.map(Action::Identities))
                .chain([Action::Delta(
                    "in",
                    Some("s"),
                    delta(vec![], "s", false, false),
                )]),
        );
        rig.run(&script, &FULL).unwrap();
        script.assert_done();
        assert_eq!(identities(), after);
    }
}

#[test]
fn a_search_shows_the_servers_excerpt_and_falls_back_to_the_local_text() {
    let criteria = SearchCriteria {
        text: Some("invoice".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 3)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![item("a", 30), item("b", 20), item("c", 10)],
                "s",
                false,
                false,
            ),
        ),
        Action::Hits(
            "in",
            criteria.clone(),
            vec![item("a", 30), item("c", 10)],
            vec![("c", "an <mark>invoice</mark> from the server")],
        ),
    ]);
    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let inbox = remote_mailbox(&fx, account, "in");
    let (a, b, c) = (
        remote_message(&fx, inbox, "a").unwrap(),
        remote_message(&fx, inbox, "b").unwrap(),
        remote_message(&fx, inbox, "c").unwrap(),
    );
    let mut storage = fx.storage.clone();
    for (id, text) in [
        (a, "The INVOICE <is> due"),
        (b, "Another invoice & its copy"),
        (c, "no match in the local text"),
    ] {
        storage
            .set_message_text(
                id,
                &crate::MessageText {
                    text: text.to_owned(),
                    preview: String::new(),
                    has_attachments: false,
                    ..crate::MessageText::default()
                },
            )
            .unwrap();
    }

    let Response::Search(result) = engine
        .query(Query::Search(fluxmail_proto::Search {
            scope: fluxmail_proto::SearchScope::Account(account),
            criteria,
            remote: true,
            limit: 10,
            cursor: None,
        }))
        .unwrap()
    else {
        panic!("not a search answer")
    };
    assert_eq!(result.remote, fluxmail_proto::RemoteSearch::Complete);
    let mut found: Vec<MessageId> = result.messages.iter().map(|message| message.id).collect();
    found.sort_unstable();
    assert_eq!(found, [a, b, c]);
    let excerpt = |id| {
        result
            .snippets
            .iter()
            .find(|snippet| snippet.message == id)
            .map(|snippet| snippet.text.as_str())
    };
    // The server's wins where it gave one; the rest are cut from the text
    // kept here, escaped; a message the text does not match has none.
    assert_eq!(excerpt(c), Some("an <mark>invoice</mark> from the server"));
    assert_eq!(excerpt(a), Some("The <mark>INVOICE</mark> &lt;is&gt; due"));
    assert_eq!(
        excerpt(b),
        Some("Another <mark>invoice</mark> &amp; its copy")
    );
    assert_eq!(result.snippets.len(), 3);
    script.assert_done();
}

#[test]
fn a_store_that_reports_no_quota_says_so_as_unsupported() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([]);
    let error = rig
        .driver(&script)
        .serve(&rig.ctx(), &Request::Quota)
        .unwrap_err();
    let Error::Remote(error) = error else {
        panic!("expected a server error, got {error:?}");
    };
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}

#[test]
fn a_sync_keeps_importance_and_the_follow_up_flag_and_follows_their_changes() {
    let rig = Rig::new(Placement::Pending);
    let events = rig.shared.subscribe();
    let due = FollowUp {
        due: Some(1_700_000_000),
        completed: None,
    };
    let mut flagged = item("flagged", 20);
    flagged.priority = Some(Priority::High);
    flagged.follow_up = Some(due);
    let mut finished = flagged.clone();
    finished.follow_up = Some(FollowUp {
        due: Some(1_700_000_000),
        completed: Some(1_700_086_400),
    });
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![flagged, item("plain", 10)], "i1", false, false),
        ),
        Action::Delta(
            "in",
            Some("i1"),
            delta(vec![finished.clone()], "i2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let (flagged_id, plain_id) = (rig.message(inbox, "flagged"), rig.message(inbox, "plain"));
    let stored = |id| {
        rig.shared
            .lock()
            .unwrap()
            .summaries(&[id])
            .unwrap()
            .remove(0)
    };
    assert_eq!(
        (stored(flagged_id).priority, stored(flagged_id).follow_up),
        (Some(Priority::High), Some(due))
    );
    assert_eq!(
        (stored(plain_id).priority, stored(plain_id).follow_up),
        (None, None)
    );
    while events.try_recv().is_ok() {}

    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    assert_eq!(stored(flagged_id).follow_up, finished.follow_up);
    let announced = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, Event::MessagesUpserted(rows)
            if rows.iter().any(|row| row.id == flagged_id && row.follow_up == finished.follow_up))
    });
    assert!(announced, "the change reaches subscribers");
    script.assert_done();
}

#[test]
fn a_graph_account_moves_messages_between_focused_and_other_and_stores_the_result() {
    let mut mail = item("mail", 20);
    mail.focused = Some(true);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![mail], "i1", false, false)),
        Action::Focused(vec!["mail"], false),
    ]);
    let (fx, engine, events, account) =
        started(ServerSettings::Graph(GraphSettings::default()), &script);
    let inbox = remote_mailbox(&fx, account, "in");
    let message = remote_message(&fx, inbox, "mail").unwrap();
    let focused = || fx.storage.summaries(&[message]).unwrap()[0].focused;
    assert_eq!(focused(), Some(true));
    while events.try_recv().is_ok() {}

    engine
        .execute(Command::SetFocused {
            messages: vec![message],
            focused: false,
        })
        .unwrap();

    assert_eq!(focused(), Some(false));
    let announced = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, Event::MessagesUpserted(rows)
            if rows.iter().any(|row| row.id == message && row.focused == Some(false)))
    });
    assert!(announced);
    script.assert_done();
}

#[test]
fn a_graph_account_lists_and_sets_keyword_colors() {
    let colors = vec![KeywordColor {
        keyword: "Plans".to_owned(),
        color: KeywordHue::Teal,
    }];
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
        Action::KeywordColors(colors.clone()),
        Action::ColorKeyword("Travel", KeywordHue::DarkBlue),
    ]);
    let (_fx, engine, _events, account) =
        started(ServerSettings::Graph(GraphSettings::default()), &script);

    let Response::KeywordColors(listed) = engine.query(Query::KeywordColors { account }).unwrap()
    else {
        panic!("expected keyword colors");
    };
    assert_eq!(listed, colors);
    engine
        .execute(Command::SetKeywordColor {
            account,
            keyword: "  Travel ".to_owned(),
            color: KeywordHue::DarkBlue,
        })
        .unwrap();
    script.assert_done();
}

#[test]
fn a_gmail_account_refuses_focused_and_keyword_colors_without_asking_its_server() {
    let script = Script::new([
        Action::Folders(vec![folder("INBOX", "Inbox", None, 1)]),
        Action::Delta(
            "INBOX",
            None,
            delta(vec![item("mail", 20)], "i1", false, false),
        ),
    ]);
    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let message = remote_message(&fx, remote_mailbox(&fx, account, "INBOX"), "mail").unwrap();
    let connects = script.connects();
    let kind = |error: Error| Failure::from(error).kind;

    let refused = [
        engine
            .execute(Command::SetFocused {
                messages: vec![message],
                focused: true,
            })
            .unwrap_err(),
        engine.query(Query::KeywordColors { account }).unwrap_err(),
        engine
            .execute(Command::SetKeywordColor {
                account,
                keyword: "Plans".to_owned(),
                color: KeywordHue::Red,
            })
            .unwrap_err(),
    ];

    assert!(
        refused
            .into_iter()
            .all(|error| kind(error) == FailureKind::Unsupported)
    );
    assert_eq!(script.connects(), connects, "nothing asked the server");
    script.assert_done();
}

#[test]
fn large_store_message_uses_lazy_fetch_body_and_transitions_remote_to_cached() {
    let mut large = item("big-mail", 100);
    large.size = 2 * 1024 * 1024;
    large.has_attachments = Some(true);
    let lazy_body = fluxmail_proto::MessageBody {
        id: fluxmail_proto::MessageId::new(0),
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        text: Some("See attached PDF.".to_owned()),
        html: None,
        attachments: vec![fluxmail_proto::Attachment {
            part: PartId("blob-pdf-1".to_owned()),
            name: Some("report.pdf".to_owned()),
            mime_type: "application/pdf".to_owned(),
            size: 1_800_000,
            content_id: None,
            inline: false,
            location: fluxmail_proto::AttachmentLocation::Remote,
        }],
        security: None,
        receipt_to: None,
        unsubscribe: None,
        report: None,
        invitation: None,
        protected_headers: None,
        verification_code: None,
        safe_html: None,
        blocked_remote: 0,
        remote_allowed: false,
        priority: None,
        sensitivity: None,
        list: None,
    };

    let mut script = Script::new([
        Action::Folders(vec![folder("INBOX", "Inbox", None, 1)]),
        Action::Delta("INBOX", None, delta(vec![large], "s1", false, false)),
        Action::Body("big-mail", Box::new(lazy_body.clone())),
        Action::PartRange("big-mail", "blob-pdf-1", 0, 4, b"%PDF".to_vec()),
        Action::Part("big-mail", "blob-pdf-1", b"%PDF-1.7 full content".to_vec()),
        Action::Body("big-mail", Box::new(lazy_body)),
    ]);
    script.features.part_ranges = true;

    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let message = remote_message(&fx, remote_mailbox(&fx, account, "INBOX"), "big-mail").unwrap();

    // 1. Opening the large message fetches structured body only (never fetch_raw).
    let Response::MessageBody(body1) = engine.query(Query::MessageBody { id: message }).unwrap()
    else {
        panic!("expected MessageBody");
    };
    assert_eq!(body1.attachments.len(), 1);
    assert_eq!(
        body1.attachments[0].location,
        fluxmail_proto::AttachmentLocation::Remote
    );
    assert!(fx.storage.message_body(message).unwrap().is_none());

    // 2. Range fetch hits fetch_part_range without pulling the full blob.
    let Response::Attachment(head) = engine
        .query(Query::Attachment {
            message,
            part: PartId("blob-pdf-1".to_owned()),
            range: Some((0, 4)),
        })
        .unwrap()
    else {
        panic!("expected Attachment range");
    };
    assert_eq!(head.0, b"%PDF");

    // 3. Full part fetch pulls the attachment on demand and caches it in message_parts.
    let Response::Attachment(full) = engine
        .query(Query::Attachment {
            message,
            part: PartId("blob-pdf-1".to_owned()),
            range: None,
        })
        .unwrap()
    else {
        panic!("expected Attachment full");
    };
    assert_eq!(full.0, b"%PDF-1.7 full content");

    // 4. Subsequent MessageBody reflects Cached location, and re-reading Attachment hits local cache.
    let Response::MessageBody(body2) = engine.query(Query::MessageBody { id: message }).unwrap()
    else {
        panic!("expected MessageBody");
    };
    assert_eq!(
        body2.attachments[0].location,
        fluxmail_proto::AttachmentLocation::Cached
    );
    let Response::Attachment(cached) = engine
        .query(Query::Attachment {
            message,
            part: PartId("blob-pdf-1".to_owned()),
            range: None,
        })
        .unwrap()
    else {
        panic!("expected cached Attachment");
    };
    assert_eq!(cached.0, b"%PDF-1.7 full content");
    script.assert_done();
}
