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

use super::replay::EXPUNGE_BATCH;
use super::*;
use crate::Clock as _;
use crate::ops::Origin;
use crate::shared::Shared;
use crate::testing::{Fixture, manual_sync};
use crate::{
    AuthError, Authorizer, BackfillPage, Delta, Engine, EngineOptions, Envelope, FlagEdits,
    IdleOutcome, Interrupt, Login, MailboxUpdate, PendingGrant, Refreshed, RemoteEdit,
    RemoteFolder, RemoteItem, RemoteReceipt, SearchHits, SecretSlot, Secrets, ServerIdentity,
    StoreConnector, StoreFeatures, Token, TokenPurpose,
};

pub(crate) enum Action {
    Connect {
        username: &'static str,
        bearer: &'static str,
    },
    Folders(Vec<RemoteFolder>),
    FoldersFailure(RemoteError),
    IdentitiesFailure(RemoteError),
    /// A folder creation the server answers with this error.
    CreateFolderFailure(RemoteError),
    Delta(&'static str, Option<&'static str>, Delta),
    /// A folder the server does not list.
    DeltaFailure(&'static str, RemoteError),
    PageFailure(RemoteError),
    Older(&'static str, &'static str, Vec<RemoteItem>),
    /// A page of old mail with files: folder, position, answer.
    Files(
        &'static str,
        (Option<i64>, u32),
        Result<crate::ArchivePage, RemoteError>,
    ),
    Backfill(&'static str, &'static str, Vec<RemoteItem>, &'static str),
    Search(&'static str, SearchCriteria, Vec<RemoteItem>),
    DuringSearch(Box<dyn FnOnce() + Send>),
    /// A search answered with the excerpts the server marked: `(item id, excerpt)`.
    Hits(
        &'static str,
        SearchCriteria,
        Vec<RemoteItem>,
        Vec<(&'static str, &'static str)>,
    ),
    Thread(&'static str, Result<Vec<RemoteItem>, RemoteError>),
    Raw(&'static str, Vec<u8>),
    RawFailure(&'static str, RemoteError),
    /// The source of a message the server no longer has.
    RawGone(&'static str),
    Body(&'static str, Box<fluxmail_proto::MessageBody>),
    Part(&'static str, &'static str, Vec<u8>),
    PartRange(&'static str, &'static str, u64, u64, Vec<u8>),
    /// Something that happens while the part that follows is sent.
    DuringPart(Box<dyn FnOnce() + Send>),
    Flags(Vec<RemoteEdit>),
    /// A flag change the server answers with this error.
    FlagsFailure(RemoteError),
    /// The lookup of a single message in a folder.
    Item(
        &'static str,
        &'static str,
        Result<Option<RemoteItem>, RemoteError>,
    ),
    /// A lookup that fails for this message alone, on a working connection.
    Unanswered(&'static str, &'static str, RemoteError),
    /// A page of message ids: folder, page token, answer.
    Ids(
        &'static str,
        Option<&'static str>,
        Result<(Vec<&'static str>, Option<&'static str>), RemoteError>,
    ),
    SearchFailure(RemoteError),
    AppendFailure(RemoteError),
    /// An import that ends with an error once the server gave it this id.
    ImportCut(&'static str, RemoteError),
    /// Something that happens while the import that follows is sent.
    DuringImport(Box<dyn FnOnce() + Send>),
    /// An import completed by its folder and id, with the flags it began with.
    FinishImport(
        &'static str,
        &'static str,
        MessageFlags,
        Result<bool, RemoteError>,
    ),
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
    /// The folder, the ids, and those that stay in other folders.
    Destroy(
        &'static str,
        Vec<&'static str>,
        Result<Vec<&'static str>, RemoteError>,
    ),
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
    /// A folder made under a parent: its name and the id it gets.
    CreateFolder(Option<&'static str>, &'static str, &'static str),
    /// A folder put under a parent (`None`: the top level) by a name.
    RenameFolder(
        &'static str,
        Option<&'static str>,
        &'static str,
        Result<(), RemoteError>,
    ),
    Submit {
        raw: Vec<u8>,
        envelope: Envelope,
        sent_folder: Option<String>,
        result: Result<(), RemoteError>,
    },
    SubmitUnfiled {
        raw: Vec<u8>,
        envelope: Envelope,
        staging: String,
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
        match self.next() {
            Some(Action::Folders(folders)) => Ok(folders),
            Some(Action::FoldersFailure(error)) => Err(error),
            _ => panic!("expected folders"),
        }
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
        match self.next() {
            Some(Action::Delta(expected_folder, expected_state, result)) => {
                assert_eq!((folder, state), (expected_folder, expected_state));
                Ok(result)
            }
            Some(Action::DeltaFailure(expected, error)) => {
                assert_eq!(folder, expected);
                Err(error)
            }
            _ => panic!("unexpected delta for {folder} from {state:?}"),
        }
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

    fn reports_whole_folder(&self, state: &str) -> bool {
        !state.starts_with("partial-")
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted archive request"
    )]
    fn archive_page(
        &mut self,
        folder: &str,
        until: Option<i64>,
        skip: u32,
        _count: u32,
    ) -> Result<crate::ArchivePage, RemoteError> {
        let Some(Action::Files(expected, position, answer)) = self.next() else {
            panic!("expected a page of files");
        };
        assert_eq!((folder, (until, skip)), (expected, position));
        answer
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
        let (expected, result) = match self.next() {
            Some(Action::Raw(expected, raw)) => (expected, Ok(Some(raw))),
            Some(Action::RawFailure(expected, error)) => (expected, Err(error)),
            Some(Action::RawGone(expected)) => (expected, Ok(None)),
            _ => panic!("expected raw"),
        };
        assert_eq!(id, expected);
        result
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
        if let Some(Action::DuringPart(happens)) =
            self.next_if(|action| matches!(action, Action::DuringPart(_)))
        {
            happens();
        }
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
    fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError> {
        let expected = match self.next() {
            Some(Action::Flags(expected)) => expected,
            Some(Action::FlagsFailure(error)) => return Err(error),
            _ => panic!("expected flags"),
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
    fn destroy(&mut self, ids: &[String], folder: &str) -> Result<Vec<String>, RemoteError> {
        let Some(Action::Destroy(expected_folder, expected, result)) = self.next() else {
            panic!("expected delete")
        };
        assert_eq!(folder, expected_folder);
        assert_eq!(ids, expected);
        result.map(|stayed| stayed.into_iter().map(str::to_owned).collect())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted message lookup"
    )]
    fn items(&mut self, folder: &str, ids: &[&str]) -> Result<Vec<crate::Lookup>, RemoteError> {
        ids.iter()
            .map(|&id| {
                let (expected_folder, expected_id, answer) = match self.next() {
                    Some(Action::Item(folder, id, Err(error)))
                        if !error.is_refusal() && error.kind != RemoteErrorKind::Deferred =>
                    {
                        (folder, id, Err(error))
                    }
                    Some(Action::Item(folder, id, result)) => (folder, id, Ok(result)),
                    Some(Action::Unanswered(folder, id, error)) => (folder, id, Ok(Err(error))),
                    _ => panic!("expected a message lookup"),
                };
                assert_eq!((folder, id), (expected_folder, expected_id));
                answer
            })
            .collect()
    }

    #[expect(clippy::panic_in_result_fn, reason = "Assert the scripted id listing")]
    fn list_ids(
        &mut self,
        folder: &str,
        _criteria: &SearchCriteria,
        page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        let Some(Action::Ids(expected_folder, expected_page, result)) = self.next() else {
            panic!("expected an id listing")
        };
        assert_eq!((folder, page), (expected_folder, expected_page));
        result.map(|(ids, next)| {
            (
                ids.into_iter().map(str::to_owned).collect(),
                next.map(str::to_owned),
            )
        })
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
        parent: Option<&str>,
        name: &str,
        _role: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        if let Some(Action::CreateFolderFailure(error)) =
            self.next_if(|action| matches!(action, Action::CreateFolderFailure(_)))
        {
            return Err(error);
        }
        let Some(Action::CreateFolder(above, wanted, id)) = self.next() else {
            panic!("unexpected folder creation")
        };
        assert_eq!((parent, name), (above, wanted));
        Ok(id.to_owned())
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Unexpected folder renames fail the test"
    )]
    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        let Some(Action::RenameFolder(expected, above, wanted, result)) = self.next() else {
            panic!("unexpected folder rename")
        };
        assert_eq!((id, parent, name), (expected, above, wanted));
        result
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
        if let Some(Action::AppendFailure(error)) =
            self.next_if(|action| matches!(action, Action::AppendFailure(_)))
        {
            return Err(error);
        }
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

    fn import(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
        created: &mut dyn FnMut(&str),
    ) -> Result<String, RemoteError> {
        if let Some(Action::ImportCut(id, error)) =
            self.next_if(|action| matches!(action, Action::ImportCut(..)))
        {
            created(id);
            return Err(error);
        }
        if let Some(Action::DuringImport(happens)) =
            self.next_if(|action| matches!(action, Action::DuringImport(_)))
        {
            happens();
        }
        self.append(folder, raw, flags, Some(received))
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "Assert the scripted completion of an import"
    )]
    fn finish_import(
        &mut self,
        folder: &str,
        id: &str,
        raw: &[u8],
        flags: MessageFlags,
        _received: i64,
    ) -> Result<bool, RemoteError> {
        let Some(Action::FinishImport(expected_folder, expected_id, expected_flags, result)) =
            self.next()
        else {
            panic!("unexpected completion of an import")
        };
        assert_eq!(
            (folder, id, raw, flags),
            (expected_folder, expected_id, RAW, expected_flags)
        );
        result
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
        reason = "Assert the scripted submission request"
    )]
    fn submit_unfiled(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        staging: &str,
    ) -> Result<(), RemoteError> {
        let Some(Action::SubmitUnfiled {
            raw: expected,
            envelope: expected_envelope,
            staging: expected_staging,
            result,
        }) = self.next()
        else {
            panic!("expected a submission that keeps no copy")
        };
        assert_eq!(raw, expected);
        assert_eq!(*envelope, expected_envelope);
        assert_eq!(staging, expected_staging);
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
        let (expected_folder, expected_criteria, result) = match self.next() {
            Some(Action::Search(folder, criteria, result)) => (folder, criteria, result),
            Some(Action::SearchFailure(error)) => return Err(error),
            _ => panic!("expected search"),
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
        if let Some(Action::DuringSearch(happens)) =
            self.next_if(|action| matches!(action, Action::DuringSearch(_)))
        {
            happens();
        }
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
        match self.next_if(|action| {
            matches!(action, Action::Identities(_) | Action::IdentitiesFailure(_))
        }) {
            Some(Action::Identities(identities)) => Ok(identities),
            Some(Action::IdentitiesFailure(error)) => Err(error),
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

    /// A full round of a driver that is kept, as between two reconnects.
    fn round(&self, driver: &mut StoreDriver) {
        driver
            .sync(&self.ctx(), &FULL, &mut |_| ControlFlow::Continue(()))
            .unwrap();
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
        received: Some(date),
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
        arrived: items.iter().map(|item| item.id.clone()).collect(),
        upserted: items,
        state: state.to_owned(),
        more,
        reset,
        ..Delta::default()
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
fn a_gmail_message_dated_by_its_arrival_is_not_transferred_into_its_folder_twice() {
    const DATED: &[u8] = b"From: bob@example.org\r\nSubject: Report\r\nMessage-ID: <report@x>\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\nHello\r\n";
    let fx = Fixture::new();
    let account = fx.account("ada@googlemail.com").id;
    fx.secrets
        .set(SecretSlot::OAuthRefresh(account), "google\nrefresh")
        .unwrap();
    // It arrived 90 seconds after the time its `Date` header gives.
    let listed = RemoteItem {
        subject: "Report".to_owned(),
        from: Some(crate::testing::person(None, "bob@example.org")),
        message_id: Some("report@x".to_owned()),
        ..item("gmail-message", 1_764_547_290)
    };
    let script = Script::new([
        Action::Folders(vec![folder("INBOX", "Inbox", None, 1)]),
        Action::Delta("INBOX", None, delta(vec![listed], "100", false, false)),
        Action::Raw("gmail-message", DATED.to_vec()),
    ]);
    let mut services = fx.services();
    services.gmail = Box::new(script.clone());
    services.authorizer = Box::new(NativeGrant(OAuthProvider::Google, TokenPurpose::Mail));
    let engine = Engine::new(services, manual_sync(3));
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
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
    let inbox = fx.storage.mailboxes(Some(account)).unwrap()[0].mailbox.id;

    engine
        .execute(Command::ImportMessages {
            mailbox: inbox,
            format: fluxmail_proto::MessageFormat::Eml,
            data: fluxmail_proto::Bytes(DATED.to_vec()),
        })
        .unwrap();
    let report = loop {
        if let Event::MailImported(report) = events.recv_blocking().unwrap() {
            break report;
        }
    };
    assert_eq!(
        (report.stored, report.skipped, report.unconfirmed),
        (0, 1, 0)
    );
    script.assert_done();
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
    let mut pushed = item("dirty", 20);
    pushed.flags.seen = true;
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
        Action::Item("in", "dirty", Ok(Some(pushed))),
        Action::Item("in", "gone", Ok(None)),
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
        .push_front(Action::Flags(vec![RemoteEdit {
            id: "dirty".to_owned(),
            flags: crate::testing::seen(),
            edits: FlagEdits {
                flags: crate::testing::seen(),
                ..FlagEdits::default()
            },
        }]));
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
        started: None,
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
fn an_import_whose_answer_was_lost_is_found_instead_of_uploaded_again() {
    let mut rig = Rig::new(Placement::Pending);
    let imported = RemoteItem {
        message_id: Some("m@example.com".to_owned()),
        ..item("a", 1_700_000_000)
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![imported.clone()], "s1", false, false),
        ),
        Action::AppendFailure(RemoteError::new(
            RemoteErrorKind::Unreachable,
            "response lost",
        )),
        Action::Search(
            "in",
            SearchCriteria {
                since: Some(1_700_000_000),
                before: Some(1_700_000_001),
                ..SearchCriteria::default()
            },
            vec![
                item("unrelated", 1_700_000_000),
                RemoteItem {
                    id: "stored".to_owned(),
                    ..imported
                },
            ],
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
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
        started: None,
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
    );
    rig.restart();
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    assert_eq!(rig.message(inbox, "stored"), message);
    script.assert_done();
}

#[test]
fn an_import_cut_short_is_finished_by_its_id_after_a_restart() {
    let lost = || RemoteError::new(RemoteErrorKind::Unreachable, "connection lost");
    let began = MessageFlags::default();
    // (whether the server still has it, the id the message ends up with)
    for (held, stored) in [(true, "half"), (false, "whole")] {
        let mut rig = Rig::new(Placement::Pending);
        let imported = RemoteItem {
            message_id: Some("m@example.com".to_owned()),
            ..item("a", 1_700_000_000)
        };
        let mut actions = vec![
            Action::Folders(vec![folder("in", "Inbox", None, 1)]),
            Action::Delta("in", None, delta(vec![imported], "s1", false, false)),
            Action::ImportCut("half", lost()),
            // Cut short again, it keeps its id.
            Action::FinishImport("in", "half", began, Err(lost())),
            Action::FinishImport("in", "half", began, Ok(held)),
        ];
        if !held {
            // Nothing to look for: the id told that it is gone.
            actions.push(Action::Append {
                folder: "in",
                raw: RAW.to_vec(),
                flags: began,
                received: Some(1_700_000_000),
                id: "whole",
            });
        }
        let script = Script::new(actions);
        rig.run(&script, &FULL).unwrap();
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
            started: None,
        });
        for _ in 0..2 {
            assert!(
                matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
            );
            rig.restart();
        }
        rig.run(&script, &Scope::Only(vec![])).unwrap();
        assert_eq!(rig.message(inbox, stored), message);
        script.assert_done();
    }
}

#[test]
fn an_import_is_uploaded_when_the_server_refuses_to_look_for_it() {
    let mut rig = Rig::new(Placement::Pending);
    let imported = RemoteItem {
        message_id: Some("m@example.com".to_owned()),
        ..item("a", 1_700_000_000)
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![imported], "s1", false, false)),
        Action::AppendFailure(RemoteError::new(
            RemoteErrorKind::Unreachable,
            "response lost",
        )),
        // Held back, the lookup is due again in the next round.
        Action::SearchFailure(RemoteError::new(RemoteErrorKind::RateLimited, "slow down")),
        Action::SearchFailure(RemoteError::new(RemoteErrorKind::Protocol, "bad query")),
        Action::Append {
            folder: "in",
            raw: RAW.to_vec(),
            flags: MessageFlags::default(),
            received: Some(1_700_000_000),
            id: "stored",
        },
    ]);
    rig.run(&script, &FULL).unwrap();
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
        started: None,
    });
    for kind in [RemoteErrorKind::Unreachable, RemoteErrorKind::RateLimited] {
        assert!(
            matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == kind)
        );
        rig.restart();
    }
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert_eq!(rig.message(inbox, "stored"), message);
    assert_eq!(
        rig.shared
            .lock()
            .unwrap()
            .message_body(message)
            .unwrap()
            .as_deref(),
        Some(RAW)
    );
}

#[test]
fn an_archive_elsewhere_announces_the_surviving_label_and_its_reply_reminder() {
    let rig = Rig::new(Placement::Direct);
    let mut gone = delta(vec![], "done", false, false);
    gone.removed.push("invoice".to_owned());
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            RemoteFolder {
                role: Some(MailboxRole::All),
                ..folder("all", "All Mail", None, 1)
            },
        ]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("invoice", 15)], "old", false, false),
        ),
        Action::Delta(
            "all",
            None,
            delta(vec![item("invoice", 15)], "rest", false, false),
        ),
        Action::Delta("in", Some("old"), gone),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let source = rig.message(inbox, "invoice");
    let held = rig.message(rig.mailbox("all").mailbox.id, "invoice");
    let reminder = fluxmail_proto::ReplyReminder {
        message: source,
        account: rig.account,
        due: 5000,
        fired: false,
    };
    rig.shared
        .lock()
        .unwrap()
        .put_reply_reminder(&reminder)
        .unwrap();
    let events = rig.shared.subscribe();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    script.assert_done();
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(events.contains(&Event::MessagesRemoved { ids: vec![source] }));
    assert!(events.contains(&Event::ReplyRemindersChanged(vec![
        fluxmail_proto::ReplyReminder {
            message: held,
            ..reminder
        }
    ])));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(rows)
        if rows.iter().any(|m| m.id == held && m.follow_up.is_some_and(|f| f.due == Some(5000)))))
    );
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
        Action::Item("in", "gone", Ok(None)),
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
    assert!(!rig.mailbox("in").mailbox.has_older);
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
    assert!(!rig.mailbox("in").mailbox.has_older);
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
                    approval: None,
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
    assert!(!rig.mailbox("in").mailbox.has_older);
    assert_eq!(rig.message(inbox, "next"), next);
    assert_eq!(rig.message(inbox, "last"), last);
    driver.serve(&rig.ctx(), &older).unwrap();
    script.assert_done();
}

#[test]
fn old_mail_is_examined_from_where_it_was_left_and_stored_only_when_opened() {
    use crate::driver::Archived;

    let rig = Rig::new(Placement::Direct);
    let held = |id: &str, date: i64, files: usize| {
        let file = |n: usize| fluxmail_proto::Attachment {
            part: PartId(String::new()),
            name: Some(format!("{id}-{n}.pdf")),
            mime_type: "application/pdf".to_owned(),
            size: 1,
            content_id: None,
            inline: false,
            location: fluxmail_proto::AttachmentLocation::Remote,
        };
        Some(crate::ArchivedFiles::of(
            item(id, date),
            (0..files).map(file).collect(),
        ))
    };
    // Received at that time, how many of them: their dates are of no account.
    let page = |messages, more, oldest| {
        Ok(crate::ArchivePage {
            messages,
            more,
            oldest: Some(oldest),
        })
    };
    let script = Script::new([
        Action::Folders(vec![folder("root", "Inbox", None, 9)]),
        Action::Delta(
            "root",
            None,
            delta(vec![item("new", 300)], "i", false, false),
        ),
        Action::Files(
            "root",
            (None, 0),
            page(vec![held("a", 7, 1), held("b", 100, 2)], true, (100, 1)),
        ),
        // A page that is lost is asked for again as it was.
        Action::Files(
            "root",
            (Some(100), 1),
            Err(RemoteError::new(RemoteErrorKind::RateLimited, "slow down")),
        ),
        // One of the same second, one that cannot be read, one without files.
        Action::Files(
            "root",
            (Some(100), 1),
            page(
                vec![held("c", 100, 1), None, held("d", 100, 0)],
                true,
                (100, 2),
            ),
        ),
        Action::Files(
            "root",
            (Some(100), 4),
            page(vec![held("e", 300, 1)], false, (50, 1)),
        ),
        Action::Item("root", "b", Ok(Some(item("b", 100)))),
        Action::Item("root", "c", Ok(None)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("root").mailbox.id;
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    let request = Request::Archive {
        mailbox: inbox,
        count: 100,
    };
    let coverage = || {
        let storage = rig.shared.lock().unwrap();
        storage.archive_coverage(inbox).unwrap().unwrap()
    };
    let mut examine = || driver.serve(&ctx, &request).and_then(Reply::archived);
    assert_eq!(examine().unwrap(), Archived::Advanced);
    let first = coverage();
    assert!(examine().is_err());
    assert_eq!(coverage(), first);
    assert_eq!(examine().unwrap(), Archived::Advanced);
    assert_eq!(examine().unwrap(), Archived::Complete);
    // Nothing is asked once all was examined.
    assert_eq!(examine().unwrap(), Archived::Complete);
    let whole = coverage();
    assert_eq!(
        (whole.examined, whole.missed, whole.oldest),
        (6, 1, Some(50))
    );
    let account = rig.mailbox("root").mailbox.account;
    let stored = |remote: &str| {
        let storage = rig.shared.lock().unwrap();
        !storage
            .refs_by_remote(inbox, &[remote.to_owned()])
            .unwrap()
            .is_empty()
    };
    assert_eq!(rig.shared.lock().unwrap().archive_len(account).unwrap(), 4);
    assert!(stored("new") && !stored("a") && !stored("b"));

    let mut open = |remote: &str| {
        let request = Request::OpenArchived {
            mailbox: inbox,
            remote: remote.to_owned(),
        };
        let reply = driver.serve(&ctx, &request).unwrap();
        reply.hits().unwrap().0.len()
    };
    assert_eq!(open("b"), 1);
    assert_eq!(open("c"), 0);
    assert!(stored("b") && !stored("a") && !stored("c"));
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
    assert!(!rig.mailbox("root").mailbox.has_older);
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
                approval: None,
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
        cache: true,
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
        quiet: false,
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
        quiet: false,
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
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("known", 20)], "f", false, false),
        ),
        Action::Ids("in", None, Ok((vec!["old"], None))),
        Action::Destroy(
            "in",
            vec!["known", "old"],
            Err(RemoteError::new(RemoteErrorKind::Unreachable, "offline")),
        ),
        Action::Destroy("in", vec!["known", "old"], Ok(vec![])),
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
        keep: Vec::new(),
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
fn emptying_a_large_folder_goes_on_where_the_quota_stopped_it() {
    let rig = Rig::new(Placement::Direct);
    let quota = || RemoteError::new(RemoteErrorKind::Paced, "quota");
    let ids: Vec<&'static str> = (0..=EXPUNGE_BATCH)
        .map(|n| &*format!("{n:04}").leak())
        .collect();
    let (first, rest) = ids.split_at(1);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Trash", None, 0)]),
        Action::Delta("in", None, delta(vec![], "f", false, false)),
        Action::Ids("in", None, Ok((first.to_vec(), Some("p2")))),
        Action::Ids("in", Some("p2"), Err(quota())),
        // The next round neither lists the first page again,
        Action::Ids("in", Some("p2"), Ok((rest.to_vec(), None))),
        Action::Destroy("in", rest.to_vec(), Ok(vec![])),
        Action::Destroy("in", first.to_vec(), Err(quota())),
        // nor deletes again what is gone.
        Action::Destroy("in", first.to_vec(), Ok(vec![])),
        Action::Folders(vec![folder("in", "Trash", None, 0)]),
        Action::Delta("in", Some("f"), delta(vec![], "f", false, false)),
    ]);
    let mut driver = rig.driver(&script);
    let mut round =
        |scope: &Scope| driver.sync(&rig.ctx(), scope, &mut |_| ControlFlow::Continue(()));
    round(&FULL).unwrap();
    rig.queue(Op::StoreExpunge {
        mailbox: rig.mailbox("in").mailbox.id,
        known: Vec::new(),
        snapshot: None,
        keep: Vec::new(),
    });
    for _ in 0..2 {
        assert!(
            matches!(round(&Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Paced)
        );
    }
    round(&Scope::Only(vec![])).unwrap();
    script.assert_done();
}

fn refusal() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, "read only")
}

/// Marks `id` read here, for the next round to tell the server.
fn read_here(rig: &Rig, id: MessageId) {
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    rig.shared
        .lock()
        .unwrap()
        .set_flags(&[(id, seen)], true)
        .unwrap();
}

fn is_seen(rig: &Rig, id: MessageId) -> bool {
    let location = rig.shared.lock().unwrap().message_location(id).unwrap();
    location.unwrap().flags.seen
}

/// The server's own answer that it failed.
fn failed() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "HTTP 500").as_answer()
}

#[test]
fn a_folder_the_server_fails_at_does_not_keep_mail_from_the_others() {
    let rig = Rig::new(Placement::Direct);
    let folders = || {
        Action::Folders(vec![
            folder("bad", "Bad", None, 1),
            folder("good", "Good", None, 1),
        ])
    };
    let script = Script::new([
        folders(),
        Action::DeltaFailure("bad", failed()),
        Action::Delta("good", None, delta(vec![item("a", 1)], "g1", false, false)),
        // The one that failed comes last now.
        folders(),
        Action::Delta("good", Some("g1"), delta(vec![], "g2", false, false)),
        Action::Delta("bad", None, delta(vec![item("b", 1)], "b1", false, false)),
        // And in its place again once it went well.
        folders(),
        Action::Delta("bad", Some("b1"), delta(vec![], "b1", false, false)),
        Action::Delta("good", Some("g2"), delta(vec![], "g2", false, false)),
    ]);
    let mut driver = rig.driver(&script);
    let mut round = || {
        driver
            .sync(&rig.ctx(), &FULL, &mut |_| ControlFlow::Continue(()))
            .unwrap();
        driver.take_refusal().map(|error| error.kind)
    };
    assert_eq!(round(), Some(RemoteErrorKind::Deferred));
    rig.message(rig.mailbox("good").mailbox.id, "a");
    assert_eq!(round(), None);
    rig.message(rig.mailbox("bad").mailbox.id, "b");
    assert_eq!(round(), None);
    script.assert_done();
}

#[test]
fn a_server_that_fails_at_every_folder_ends_the_round() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![
            folder("a", "A", None, 1),
            folder("b", "B", None, 1),
            folder("c", "C", None, 1),
            folder("d", "D", None, 1),
        ]),
        Action::DeltaFailure("a", failed()),
        Action::DeltaFailure("b", failed()),
        Action::DeltaFailure("c", failed()),
    ]);
    assert!(matches!(
        rig.run(&script, &FULL),
        Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable
    ));
    script.assert_done();
}

#[test]
fn a_change_the_server_fails_at_holds_back_neither_the_others_nor_new_mail() {
    let rig = Rig::new(Placement::Direct);
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 2), item("b", 1)], "s1", false, false),
        ),
        // Both, then each on its own.
        Action::FlagsFailure(failed()),
        Action::FlagsFailure(failed()),
        Action::Flags(vec![RemoteEdit {
            id: "b".to_owned(),
            flags: seen,
            edits: FlagEdits {
                flags: seen,
                ..FlagEdits::default()
            },
        }]),
        Action::Delta(
            "in",
            Some("s1"),
            delta(vec![item("new", 3)], "s2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let (a, b) = (rig.message(inbox, "a"), rig.message(inbox, "b"));
    read_here(&rig, a);
    read_here(&rig, b);
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    script.assert_done();
    rig.message(inbox, "new");
    // The change stays, here and for the next round.
    assert!(is_seen(&rig, a) && is_seen(&rig, b));
    let waiting = rig
        .shared
        .lock()
        .unwrap()
        .dirty_messages(rig.account)
        .unwrap();
    assert_eq!(waiting.iter().map(|item| item.id).collect::<Vec<_>>(), [a]);
}

#[test]
fn a_refused_flag_change_restores_the_message_and_still_announces_new_mail() {
    let rig = Rig::new(Placement::Direct);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 2)]);
    let script = Script::new([
        inbox(),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 2), item("old", 1)], "s1", false, false),
        ),
        // The batch, then the message on its own.
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item("in", "a", Ok(Some(item("a", 2)))),
        inbox(),
        Action::Delta(
            "in",
            Some("s1"),
            delta(vec![item("new", 3)], "s2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    read_here(&rig, message);
    let events = rig.shared.subscribe();
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![inbox])), Err(Error::Remote(error)) if error.is_refusal())
    );
    assert!(!is_seen(&rig, message));
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .dirty_messages(rig.account)
            .unwrap()
            .is_empty()
    );
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(
        news(&events),
        [(rig.account, vec![rig.message(inbox, "new")])]
    );
    // Mail outside the delta stays.
    rig.message(inbox, "old");
    script.assert_done();
}

#[test]
fn a_folder_listed_anew_after_a_refusal_drops_ghosts_and_announces_new_mail() {
    let rig = Rig::new(Placement::Direct);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 2)]);
    let script = Script::new([
        inbox(),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 2), item("ghost", 1)], "s1", false, false),
        ),
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item(
            "in",
            "a",
            Err(RemoteError::new(RemoteErrorKind::Unsupported, "no lookup")),
        ),
        inbox(),
        Action::Delta(
            "in",
            Some("s1"),
            delta(vec![item("new", 3)], "s2", false, false),
        ),
        Action::Delta(
            "in",
            None,
            delta(vec![item("new", 3), item("a", 2)], "s3", false, false),
        ),
        Action::Item("in", "ghost", Ok(None)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    let ghost = rig.message(inbox, "ghost");
    read_here(&rig, message);
    let events = rig.shared.subscribe();
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![inbox])), Err(Error::Remote(error)) if error.is_refusal())
    );
    assert!(!is_seen(&rig, message));
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .message_location(ghost)
            .unwrap()
            .is_none()
    );
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(
        news(&events),
        [(rig.account, vec![rig.message(inbox, "new")])]
    );
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s3"));
    script.assert_done();
}

#[test]
fn a_refused_move_that_merged_here_brings_the_message_back() {
    let rig = Rig::new(Placement::Direct);
    let folders = || {
        Action::Folders(vec![
            folder("from", "Inbox", None, 1),
            folder("to", "Other", None, 1),
        ])
    };
    let script = Script::new([
        folders(),
        Action::Delta("from", None, delta(vec![item("m", 1)], "f", false, false)),
        Action::Delta("to", None, delta(vec![item("m", 1)], "t", false, false)),
        Action::Move("m", "from", "to", Err(refusal())),
        Action::Item("from", "m", Ok(Some(item("m", 1)))),
        folders(),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let moved = rig.message(from, "m");
    let origin = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(moved, &storage.message_location(moved).unwrap().unwrap());
        // The copy at `to` took its place.
        storage.delete_messages(&[moved]).unwrap();
        origin
    };
    rig.queue(Op::Move {
        items: vec![origin],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: false,
        quiet: false,
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    rig.message(from, "m");
    rig.message(to, "m");
    assert_eq!(rig.mailbox("from").sync_state.as_deref(), Some("f"));
    script.assert_done();
}

/// Whether `remote` is stored in `mailbox`.
fn holds(rig: &Rig, mailbox: MailboxId, remote: &str) -> bool {
    let refs = rig
        .shared
        .lock()
        .unwrap()
        .refs_by_remote(mailbox, &[remote.to_owned()])
        .unwrap();
    !refs.is_empty()
}

fn queue_is_empty(rig: &Rig) -> bool {
    let queued = rig.shared.lock().unwrap().queued_ops(rig.account).unwrap();
    queued.is_empty()
}

/// Moves `id` to `to` here, and queues the move.
fn move_here(rig: &Rig, id: MessageId, to: MailboxId) {
    let origin = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(id, &storage.message_location(id).unwrap().unwrap());
        storage.move_messages(&[id], to, true).unwrap();
        origin
    };
    rig.queue(Op::Move {
        items: vec![origin],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: false,
        quiet: false,
    });
}

#[test]
fn a_message_whose_move_was_refused_survives_emptying_the_folder_it_was_to_leave() {
    let rig = Rig::new(Placement::Pending);
    let folders = || {
        Action::Folders(vec![
            folder("trash", "Trash", None, 1),
            folder("to", "Other", None, 0),
        ])
    };
    let script = Script::new([
        folders(),
        Action::Delta("trash", None, delta(vec![item("m", 20)], "f", false, false)),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
        Action::Move("m", "trash", "to", Err(refusal())),
        Action::Ids("trash", None, Ok((vec!["m", "x"], None))),
        Action::Destroy("trash", vec!["x"], Ok(vec![])),
        folders(),
        Action::Delta(
            "trash",
            None,
            delta(vec![item("m", 20)], "f2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let trash = rig.mailbox("trash").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let message = rig.message(trash, "m");
    move_here(&rig, message, to);
    rig.queue(Op::StoreExpunge {
        mailbox: trash,
        known: Vec::new(),
        snapshot: None,
        keep: Vec::new(),
    });
    rig.shared.lock().unwrap().clear_mailbox(trash).unwrap();
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    assert_eq!(rig.message(trash, "m"), message);
    assert!(queue_is_empty(&rig));
    script.assert_done();
}

#[test]
fn a_folder_is_not_deleted_with_a_message_whose_move_out_of_it_was_refused() {
    let rig = Rig::new(Placement::Pending);
    let folders = || {
        Action::Folders(vec![
            folder("from", "Old", None, 1),
            folder("to", "Other", None, 0),
        ])
    };
    let script = Script::new([
        folders(),
        Action::Delta("from", None, delta(vec![item("m", 20)], "f", false, false)),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
        // No deletion of the folder follows.
        Action::Move("m", "from", "to", Err(refusal())),
        folders(),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    move_here(&rig, rig.message(from, "m"), to);
    delete_here(&rig, from);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    assert!(queue_is_empty(&rig));
    script.assert_done();
    // It is shown again, for its next sync to fill.
    rig.mailbox("from");
}

/// "from" with "m" and "x", and "to": all listed, so that emptying "from"
/// settles at once which messages it takes. The engine is there to queue
/// what the person does; it has no worker, as the account had no settings
/// when it started.
fn listed_in_full(script: &Script) -> (Rig, Engine, MailboxId, MailboxId) {
    let rig = Rig::new(Placement::Pending);
    rig.run(script, &FULL).unwrap();
    let engine = Engine::new(rig.fixture.services(), manual_sync(3));
    rig.shared
        .lock()
        .unwrap()
        .set_account_settings(
            rig.account,
            &ServerSettings::Graph(GraphSettings::default()),
        )
        .unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    (rig, engine, from, to)
}

fn two_folders_listed() -> [Action; 3] {
    [
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 0),
        ]),
        Action::Delta(
            "from",
            None,
            delta(vec![item("m", 20), item("x", 10)], "f", false, false),
        ),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
    ]
}

/// The folders as listed once "x" is deleted from "from".
fn only_m_left() -> Action {
    Action::Folders(vec![
        folder("from", "Old", None, 1),
        folder("to", "Other", None, 0),
    ])
}

/// Whether the queued emptying has settled on `id` among others.
fn emptying_selected(rig: &Rig, id: &str) -> bool {
    let queued = rig.shared.lock().unwrap().queued_ops(rig.account).unwrap();
    queued.iter().filter_map(Op::decode).any(|op| {
        matches!(op, Op::StoreExpunge { snapshot: Some(ids), .. }
            if ids.iter().any(|selected| selected == id))
    })
}

#[test]
fn emptying_a_folder_listed_in_full_spares_mail_whose_copy_was_refused() {
    let script = Script::new(two_folders_listed().into_iter().chain([
        Action::Copy("m", "to", Err(refusal())),
        Action::Destroy("from", vec!["x"], Ok(vec![])),
        only_m_left(),
        Action::Delta("from", None, delta(vec![item("m", 20)], "f2", false, false)),
    ]));
    let (rig, engine, from, to) = listed_in_full(&script);
    engine
        .execute(Command::CopyMessages {
            messages: vec![rig.message(from, "m")],
            to,
        })
        .unwrap();
    engine.execute(Command::EmptyMailbox { id: from }).unwrap();
    assert!(emptying_selected(&rig, "m"));

    let result = rig.run(&script, &Scope::Only(vec![]));

    assert!(matches!(result, Err(Error::Remote(error)) if error.is_refusal()));
    assert!(queue_is_empty(&rig));
    script.assert_done();
}

#[test]
fn emptying_a_folder_listed_in_full_spares_mail_moving_to_another_account() {
    let script = Script::new(two_folders_listed().into_iter().chain([
        Action::Destroy("from", vec!["x"], Ok(vec![])),
        only_m_left(),
        Action::Delta("from", None, delta(vec![item("m", 20)], "f2", false, false)),
    ]));
    let (rig, engine, from, to) = listed_in_full(&script);
    let source = rig.message(from, "m");
    let other = rig.fixture.account("bob@example.com").id;
    Op::Append {
        mailbox: to,
        items: vec![source],
        sources: vec![ops::Sourced {
            copy: source,
            source,
        }],
        started: None,
    }
    .enqueue(&mut rig.shared.lock().unwrap(), other, 1000)
    .unwrap();
    engine.execute(Command::EmptyMailbox { id: from }).unwrap();
    assert!(emptying_selected(&rig, "m"));

    rig.run(&script, &Scope::Only(vec![])).unwrap();

    assert_eq!(rig.message(from, "m"), source);
    assert!(queue_is_empty(&rig));
    script.assert_done();
}

#[test]
fn what_is_queued_before_a_folder_deletion_given_up_is_still_carried_out() {
    for emptied in [false, true] {
        let mut actions = Vec::from(two_folders_listed());
        actions.push(Action::Move("m", "from", "to", Err(refusal())));
        if emptied {
            actions.push(Action::Ids("from", None, Ok((vec!["m", "x"], None))));
        }
        actions.push(Action::Destroy("from", vec!["x"], Ok(vec![])));
        // The folder is not deleted, but listed again.
        actions.push(only_m_left());
        let script = Script::new(actions);
        let rig = Rig::new(Placement::Pending);
        rig.run(&script, &FULL).unwrap();
        let from = rig.mailbox("from").mailbox.id;
        let to = rig.mailbox("to").mailbox.id;
        let deleted = rig.message(from, "x");
        let origin = {
            let storage = rig.shared.lock().unwrap();
            Origin::of(
                deleted,
                &storage.message_location(deleted).unwrap().unwrap(),
            )
        };
        move_here(&rig, rig.message(from, "m"), to);
        rig.queue(if emptied {
            Op::StoreExpunge {
                mailbox: from,
                known: Vec::new(),
                snapshot: None,
                keep: Vec::new(),
            }
        } else {
            Op::Delete {
                items: vec![origin],
            }
        });
        delete_here(&rig, from);

        let result = rig.run(&script, &Scope::Only(vec![]));

        assert!(matches!(result, Err(Error::Remote(error)) if error.is_refusal()));
        assert!(queue_is_empty(&rig));
        script.assert_done();
        rig.mailbox("from");
    }
}

#[test]
fn a_folder_whose_deletion_is_given_up_is_shown_while_what_was_queued_before_is_put_off() {
    let rig = Rig::new(Placement::Pending);
    let listed = |count| {
        Action::Folders(vec![
            folder("from", "Old", None, count),
            folder("to", "Other", None, 0),
            folder("new", "New", None, 0),
        ])
    };
    let script = Script::new(two_folders_listed().into_iter().chain([
        Action::Move("m", "from", "to", Err(refusal())),
        Action::Destroy("from", vec!["x"], Err(put_off())),
        // Neither waits for the deletion that is not made.
        Action::CreateFolder(None, "New", "new"),
        listed(2),
        Action::Destroy("from", vec!["x"], Ok(vec![])),
        listed(1),
    ]));
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let deleted = rig.message(from, "x");
    let origin = {
        let storage = rig.shared.lock().unwrap();
        Origin::of(
            deleted,
            &storage.message_location(deleted).unwrap().unwrap(),
        )
    };
    move_here(&rig, rig.message(from, "m"), to);
    rig.queue(Op::Delete {
        items: vec![origin],
    });
    delete_here(&rig, from);
    let path = vec!["New".to_owned()];
    let made = rig
        .shared
        .lock()
        .unwrap()
        .insert_mailbox(
            rig.account,
            &crate::MailboxRecord {
                remote: ops::placeholder_remote(&path),
                path,
                role: MailboxRole::Other,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    rig.queue(Op::CreateMailbox {
        mailbox: made,
        parent: None,
        name: "New".to_owned(),
        role: None,
    });

    let result = rig.run(&script, &Scope::Only(vec![]));

    assert!(matches!(result, Err(Error::Remote(error)) if error.is_refusal()));
    rig.mailbox("from");
    assert_eq!(rig.mailbox("new").mailbox.id, made);

    rig.run(&script, &Scope::Only(vec![])).unwrap();

    assert!(queue_is_empty(&rig));
    script.assert_done();
    rig.mailbox("from");
}

#[test]
fn a_deletion_from_a_folder_nothing_knows_any_more_is_reported() {
    for emptied in [false, true] {
        let script = Script::new(two_folders_listed().into_iter().chain([if emptied {
            Action::Folders(vec![folder("to", "Other", None, 0)])
        } else {
            Action::Raw("x", b"Subject: x\r\n\r\nbody".to_vec())
        }]));
        let rig = Rig::new(Placement::Pending);
        rig.run(&script, &FULL).unwrap();
        let from = rig.mailbox("from").mailbox.id;
        let id = rig.message(from, "x");
        let origin = {
            let storage = rig.shared.lock().unwrap();
            Origin::of(id, &storage.message_location(id).unwrap().unwrap())
        };
        rig.queue(if emptied {
            Op::StoreExpunge {
                mailbox: from,
                known: Vec::new(),
                snapshot: Some(vec!["x".to_owned()]),
                keep: Vec::new(),
            }
        } else {
            Op::Delete {
                items: vec![origin],
            }
        });
        rig.shared.lock().unwrap().delete_mailbox(from).unwrap();

        let result = rig.run(&script, &Scope::Only(vec![]));

        assert!(
            matches!(&result, Err(Error::Remote(error)) if error.is_refusal()),
            "emptied {emptied}: {result:?}"
        );
        assert!(queue_is_empty(&rig));
        script.assert_done();
    }
}

#[test]
fn a_copy_turned_away_for_its_rate_is_made_once_the_server_takes_it() {
    for kind in [RemoteErrorKind::RateLimited, RemoteErrorKind::Paced] {
        let script = Script::new(two_folders_listed().into_iter().chain([
            Action::Copy("m", "to", Err(RemoteError::new(kind, "slow down"))),
            Action::Copy("m", "to", Ok("copy")),
        ]));
        let mut rig = Rig::new(Placement::Pending);
        rig.run(&script, &FULL).unwrap();
        let from = rig.mailbox("from").mailbox.id;
        let to = rig.mailbox("to").mailbox.id;
        let source = rig.message(from, "m");
        let copy = {
            let mut storage = rig.shared.lock().unwrap();
            let origin = Origin::of(source, &storage.message_location(source).unwrap().unwrap());
            let copies = storage.copy_messages(&[source], to, true).unwrap();
            ops::Copied::new(origin, copies.first().unwrap().1.id)
        };
        let id = copy.copy;
        rig.queue(Op::Copy {
            to,
            items: vec![copy],
        });

        let result = rig.run(&script, &Scope::Only(vec![]));
        assert!(matches!(result, Err(Error::Remote(error)) if error.kind == kind));
        rig.restart();
        rig.run(&script, &Scope::Only(vec![])).unwrap();

        assert_eq!(rig.message(to, "copy"), id);
        assert!(queue_is_empty(&rig));
        script.assert_done();
    }
}

#[test]
fn a_folder_deleted_again_after_it_was_kept_still_waits_for_the_move_out_of_it() {
    let listed = || {
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 0),
        ])
    };
    for (restarts, refused) in [(false, true), (true, true), (true, false)] {
        let case = format!("restarts {restarts}, refused {refused}");
        let mut rig = Rig::new(Placement::Pending);
        let script = Script::new(two_folders_listed());
        rig.run(&script, &FULL).unwrap();
        let from = rig.mailbox("from").mailbox.id;
        let to = rig.mailbox("to").mailbox.id;
        let moved = rig.message(from, "x");
        move_here(&rig, rig.message(from, "m"), to);
        move_here(&rig, moved, to);
        delete_here(&rig, from);

        // The folder is kept for "m" and listed again, while "x" waits.
        let script = Script::new([
            Action::Move("m", "from", "to", Err(refusal())),
            Action::Move("x", "from", "to", Err(put_off())),
            listed(),
            Action::Delta(
                "from",
                None,
                delta(vec![item("m", 20), item("x", 10)], "f", false, false),
            ),
        ]);
        let result = rig.run(&script, &Scope::Only(vec![from]));
        assert!(
            matches!(&result, Err(Error::Remote(error)) if error.is_refusal()),
            "{case}: {result:?}"
        );
        script.assert_done();
        assert_eq!(rig.mailbox("from").mailbox.id, from, "{case}");
        // "x" is not shown a second time, where deleting it for good would
        // delete the only one there is.
        assert!(holds(&rig, from, "m"), "{case}");
        assert!(!holds(&rig, from, "x"), "{case}");

        delete_here(&rig, from);
        if restarts {
            rig.restart();
        }
        let script = Script::new([Action::Move("x", "from", "to", Err(put_off()))]);
        rig.run(&script, &Scope::Only(vec![])).unwrap();
        script.assert_done();
        assert!(!queue_is_empty(&rig), "{case}");

        let script = Script::new(if refused {
            vec![Action::Move("x", "from", "to", Err(refusal())), listed()]
        } else {
            vec![
                Action::Move("x", "from", "to", Ok("moved")),
                Action::DeleteFolder("from"),
                Action::Folders(vec![folder("to", "Other", None, 1)]),
            ]
        });
        let result = rig.run(&script, &Scope::Only(vec![]));
        assert_eq!(result.is_err(), refused, "{case}: {result:?}");
        script.assert_done();
        assert!(queue_is_empty(&rig), "{case}");
        if refused {
            rig.mailbox("from");
        } else {
            assert_eq!(rig.message(to, "moved"), moved, "{case}");
        }
    }
}

#[test]
fn a_folder_deleted_again_around_a_message_still_to_leave_it_waits_for_the_move() {
    let every = &["low", "mid", "top"][..];
    for (deleted, again) in [(every, every), (every, &["top"][..]), (&["top"], &["top"])] {
        let case = format!("{deleted:?}, then {again:?}");
        let mut rig = Rig::new(Placement::Pending);
        let script = Script::new([
            Action::Folders(nested()),
            Action::Delta("top", None, delta(vec![], "t", false, false)),
            Action::Delta("mid", None, delta(vec![], "m", false, false)),
            Action::Delta(
                "low",
                None,
                delta(vec![item("m", 20), item("x", 10)], "l", false, false),
            ),
            Action::Delta("to", None, delta(vec![], "o", false, false)),
            Action::Delta("else", None, delta(vec![], "e", false, false)),
        ]);
        rig.run(&script, &FULL).unwrap();
        let known = every
            .iter()
            .map(|remote| rig.mailbox(remote).mailbox.id)
            .collect::<Vec<_>>();
        let to = rig.mailbox("to").mailbox.id;
        for remote in ["m", "x"] {
            move_here(&rig, rig.message(known[0], remote), to);
        }
        for remote in deleted {
            delete_here(&rig, rig.mailbox(remote).mailbox.id);
        }

        let script = Script::new([
            Action::Move("m", "low", "to", Err(refusal())),
            Action::Move("x", "low", "to", Err(put_off())),
            Action::Folders(nested()),
        ]);
        rig.run(&script, &Scope::Only(vec![])).unwrap_err();
        script.assert_done();
        let kept = every
            .iter()
            .map(|remote| rig.mailbox(remote).mailbox.id)
            .collect::<Vec<_>>();
        assert_eq!(kept, known, "{case}");

        for remote in again {
            delete_here(&rig, rig.mailbox(remote).mailbox.id);
        }
        rig.restart();
        let script = Script::new([Action::Move("x", "low", "to", Err(put_off()))]);
        rig.run(&script, &Scope::Only(vec![])).unwrap();
        script.assert_done();

        let script = Script::new([
            Action::Move("x", "low", "to", Err(refusal())),
            Action::Folders(nested()),
        ]);
        rig.run(&script, &Scope::Only(vec![])).unwrap_err();
        script.assert_done();
        assert!(queue_is_empty(&rig), "{case}");
        for remote in every {
            rig.mailbox(remote);
        }
    }
}

#[test]
fn a_folder_missing_from_one_listing_is_the_same_to_the_move_still_to_leave_it() {
    let rig = Rig::new(Placement::Pending);
    let script = Script::new(two_folders_listed());
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    move_here(&rig, rig.message(from, "x"), to);

    let waits = || Action::Move("x", "from", "to", Err(put_off()));
    let script = Script::new([
        waits(),
        Action::Folders(vec![folder("to", "Other", None, 0)]),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
        waits(),
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 0),
        ]),
        Action::Delta(
            "from",
            None,
            delta(vec![item("m", 20), item("x", 10)], "f", false, false),
        ),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    assert!(rig.shared.lock().unwrap().mailbox(from).unwrap().is_none());
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(rig.mailbox("from").mailbox.id, from);
    assert!(holds(&rig, from, "m"));
    assert!(!holds(&rig, from, "x"));

    delete_here(&rig, from);
    let script = Script::new([waits()]);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
}

#[test]
fn a_kept_folder_moved_on_the_server_since_holds_the_deletion_of_the_one_around_it() {
    let rig = Rig::new(Placement::Pending);
    let script = Script::new([
        Action::Folders(nested()),
        Action::Delta("top", None, delta(vec![], "t", false, false)),
        Action::Delta("mid", None, delta(vec![], "m", false, false)),
        Action::Delta(
            "low",
            None,
            delta(vec![item("m", 20), item("x", 10)], "l", false, false),
        ),
        Action::Delta("to", None, delta(vec![], "o", false, false)),
        Action::Delta("else", None, delta(vec![], "e", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let low = rig.mailbox("low").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    for remote in ["m", "x"] {
        move_here(&rig, rig.message(low, remote), to);
    }
    delete_here(&rig, low);

    let mut elsewhere = nested();
    elsewhere.retain(|folder| folder.id != "low");
    elsewhere.push(folder("low", "Low", Some("else"), 2));
    let script = Script::new([
        Action::Move("m", "low", "to", Err(refusal())),
        Action::Move("x", "low", "to", Err(put_off())),
        Action::Folders(elsewhere),
    ]);
    rig.run(&script, &Scope::Only(vec![])).unwrap_err();
    script.assert_done();

    // Deleting "else" would take "low" and "x" in it along.
    delete_here(&rig, rig.mailbox("else").mailbox.id);
    delete_here(&rig, low);
    let script = Script::new([Action::Move("x", "low", "to", Err(put_off()))]);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
}

/// Gives `id` what only this device has of a message.
fn keep_here(rig: &Rig, id: MessageId) {
    let mut storage = rig.shared.lock().unwrap();
    storage.set_snoozed(&[id], Some(9_000_000_000)).unwrap();
    storage
        .set_keywords(&[(id, vec!["later".to_owned()])], false)
        .unwrap();
    storage
        .set_message_body(id, RAW.to_vec(), "preview".to_owned())
        .unwrap();
}

/// Asserts that `remote` in `mailbox` is `id`, with all of [`keep_here`].
fn assert_kept(rig: &Rig, mailbox: MailboxId, remote: &str, id: MessageId) {
    assert!(holds(rig, mailbox, remote));
    assert_eq!(rig.message(mailbox, remote), id);
    let storage = rig.shared.lock().unwrap();
    let summary = storage.summaries(&[id]).unwrap().remove(0);
    assert_eq!(summary.snoozed_until, Some(9_000_000_000));
    assert_eq!(summary.keywords, ["later"]);
    assert_eq!(storage.message_body(id).unwrap().as_deref(), Some(RAW));
}

fn counts(rig: &Rig, remote: &str) -> (u32, u32) {
    let mailbox = rig.mailbox(remote).mailbox;
    (mailbox.total, mailbox.unread)
}

fn uid(rig: &Rig, id: MessageId) -> crate::Uid {
    let storage = rig.shared.lock().unwrap();
    storage.message_location(id).unwrap().unwrap().uid
}

/// The one of "m" and "x" whose uid the next message gets once it left.
fn newest(rig: &Rig, from: MailboxId) -> &'static str {
    ["m", "x"]
        .into_iter()
        .max_by_key(|remote| uid(rig, rig.message(from, remote)))
        .unwrap()
}

#[test]
fn a_message_whose_move_is_refused_returns_to_a_folder_listed_anew_since() {
    let folders = || {
        Action::Folders(vec![
            folder("from", "Old", None, 5),
            folder("to", "Other", None, 0),
        ])
    };
    let listed = || {
        let items = ["m", "x", "a", "b", "c"].map(|id| item(id, 10));
        Action::Delta("from", None, delta(items.into(), "f", false, false))
    };
    let rig = Rig::new(Placement::Pending);
    let script = Script::new([
        folders(),
        listed(),
        Action::Delta("to", None, delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let moved = rig.message(from, "x");
    let old = uid(&rig, moved);
    keep_here(&rig, moved);
    move_here(&rig, rig.message(from, "m"), to);
    move_here(&rig, moved, to);
    delete_here(&rig, from);

    // The folder is kept for "m" and listed again, while "x" waits.
    let script = Script::new([
        Action::Move("m", "from", "to", Err(refusal())),
        Action::Move("x", "from", "to", Err(put_off())),
        folders(),
        listed(),
    ]);
    rig.run(&script, &Scope::Only(vec![from])).unwrap_err();
    script.assert_done();
    let taken = ["m", "a", "b", "c"].map(|remote| uid(&rig, rig.message(from, remote)));
    assert!(taken.contains(&old), "{taken:?}, {old}");
    // As the server has them, with "x" on its way.
    assert_eq!(counts(&rig, "from"), (4, 4));
    assert_eq!(counts(&rig, "to"), (1, 1));

    let script = Script::new([Action::Move("x", "from", "to", Err(refusal())), folders()]);
    rig.run(&script, &Scope::Only(vec![])).unwrap_err();
    script.assert_done();
    assert_kept(&rig, from, "x", moved);
    for remote in ["m", "a", "b", "c"] {
        assert!(holds(&rig, from, remote), "{remote}");
    }
    assert_eq!(counts(&rig, "from"), (5, 5));
    assert_eq!(counts(&rig, "to"), (0, 0));
}

#[test]
fn a_message_whose_move_is_refused_returns_beside_mail_that_came_since() {
    let rig = Rig::new(Placement::Pending);
    let script = Script::new(two_folders_listed());
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let last = newest(&rig, from);
    let moved = rig.message(from, last);
    let old = uid(&rig, moved);
    keep_here(&rig, moved);
    move_here(&rig, moved, to);
    let folders = || {
        Action::Folders(vec![
            folder("from", "Old", None, 3),
            folder("to", "Other", None, 0),
        ])
    };

    let script = Script::new([
        Action::Move(last, "from", "to", Err(put_off())),
        folders(),
        Action::Delta(
            "from",
            Some("f"),
            delta(vec![item("new", 30)], "f2", false, false),
        ),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(uid(&rig, rig.message(from, "new")), old);
    assert_eq!(counts(&rig, "from"), (2, 2));
    assert_eq!(counts(&rig, "to"), (1, 1));

    let script = Script::new([
        Action::Move(last, "from", "to", Err(refusal())),
        folders(),
        Action::Delta("from", Some("f2"), delta(vec![], "f2", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap_err();
    script.assert_done();
    assert_kept(&rig, from, last, moved);
    assert!(holds(&rig, from, "new"));
    assert_eq!(counts(&rig, "from"), (3, 3));
    assert_eq!(counts(&rig, "to"), (0, 0));
}

#[test]
fn a_move_that_merges_copies_announces_the_events_that_follow() {
    let script = Script::new([
        Action::Folders(vec![
            folder("from", "Old", None, 1),
            folder("to", "Other", None, 1),
        ]),
        Action::Delta("from", None, delta(vec![item("m", 1)], "f", false, false)),
        Action::Delta("to", None, delta(vec![item("m", 1)], "t", false, false)),
    ]);
    let (rig, engine, from, to) = listed_in_full(&script);
    let moved = rig.message(from, "m");
    let held = rig.message(to, "m");
    let event = {
        let mut storage = rig.shared.lock().unwrap();
        let calendar = storage
            .insert_calendar(
                "Work",
                KeywordHue::Blue,
                fluxmail_proto::CalendarKind::Local,
                None,
                true,
            )
            .unwrap();
        let at = |seconds| fluxmail_proto::EventTime {
            seconds,
            zone: fluxmail_proto::EventZone::Utc,
            all_day: false,
        };
        storage
            .insert_calendar_event(&fluxmail_proto::CalendarEvent {
                id: fluxmail_proto::CalendarEventId::new(0),
                calendar: calendar.id,
                uid: "meeting@example.org".to_owned(),
                summary: "Review".to_owned(),
                description: None,
                location: None,
                start: at(3600),
                end: at(5400),
                recurrence: None,
                exdates: Vec::new(),
                overrides: Vec::new(),
                status: fluxmail_proto::EventStatus::Confirmed,
                organizer: None,
                attendees: Vec::new(),
                reminders: Vec::new(),
                message: Some(moved),
                created: 1,
                updated: 1,
            })
            .unwrap()
            .id
    };
    let events = engine.subscribe();

    engine
        .execute(Command::MoveMessages {
            messages: vec![moved],
            to,
        })
        .unwrap();

    let source = rig
        .shared
        .lock()
        .unwrap()
        .calendar_event(event)
        .unwrap()
        .and_then(|event| event.message);
    assert_eq!(source, Some(held));
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::CalendarEventsChanged))
    );
}

#[test]
fn an_unsent_move_is_undone_beside_mail_that_came_since() {
    let script = Script::new(two_folders_listed());
    let (rig, engine, from, to) = listed_in_full(&script);
    let last = newest(&rig, from);
    let moved = rig.message(from, last);
    let old = uid(&rig, moved);
    keep_here(&rig, moved);
    engine
        .execute(Command::MoveMessages {
            messages: vec![moved],
            to,
        })
        .unwrap();
    rig.shared
        .lock()
        .unwrap()
        .insert_messages(
            from,
            vec![crate::NewMessage {
                remote_id: Some("new".to_owned()),
                ..crate::NewMessage::default()
            }],
        )
        .unwrap();
    assert_eq!(uid(&rig, rig.message(from, "new")), old);

    engine
        .execute(Command::UndoMessageMoves {
            moves: vec![fluxmail_proto::MessageMove {
                message: moved,
                from,
                to,
                junk_keywords: None,
            }],
        })
        .unwrap();

    assert!(queue_is_empty(&rig));
    assert_kept(&rig, from, last, moved);
    assert!(holds(&rig, from, "new"));
}

#[test]
fn a_move_to_a_label_the_message_has_already_is_counted_once() {
    let rig = Rig::new(Placement::Direct);
    let folders = || {
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 1),
        ])
    };
    let script = Script::new([
        folders(),
        Action::Delta(
            "from",
            None,
            delta(vec![item("m", 20), item("x", 10)], "f", false, false),
        ),
        Action::Delta("to", None, delta(vec![item("x", 10)], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let mut origins = Vec::new();
    {
        let mut storage = rig.shared.lock().unwrap();
        for remote in ["m", "x"] {
            let id = storage
                .refs_by_remote(from, &[remote.to_owned()])
                .unwrap()
                .remove(0)
                .id;
            origins.push(Origin::of(
                id,
                &storage.message_location(id).unwrap().unwrap(),
            ));
            storage.move_messages(&[id], to, false).unwrap();
        }
    }
    rig.queue(Op::Move {
        items: origins,
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: false,
        quiet: false,
    });

    let script = Script::new([
        Action::Move("x", "from", "to", Err(put_off())),
        folders(),
        Action::Delta("from", Some("f"), delta(vec![], "f", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();

    script.assert_done();
    assert_eq!(counts(&rig, "from"), (0, 0));
    assert_eq!(counts(&rig, "to"), (2, 2));
}

#[test]
fn a_message_marked_read_and_then_moved_is_not_counted_unread_while_the_move_waits() {
    let rig = Rig::new(Placement::Pending);
    rig.run(&Script::new(two_folders_listed()), &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let read = rig.message(from, "x");
    read_here(&rig, read);
    move_here(&rig, read, to);

    let script = Script::new([
        Action::Move("x", "from", "to", Err(put_off())),
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 0),
        ]),
        Action::Delta("from", Some("f"), delta(vec![], "f", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(counts(&rig, "from"), (1, 1));
    assert_eq!(counts(&rig, "to"), (1, 0));

    // Moved, it is one of those the server has yet to hear were read.
    let script = Script::new([
        Action::Move("x", "from", "to", Ok("moved")),
        Action::FlagsFailure(put_off()),
        Action::Folders(vec![
            folder("from", "Old", None, 1),
            folder("to", "Other", None, 1),
        ]),
        Action::Delta("from", Some("f"), delta(vec![], "f", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(counts(&rig, "from"), (1, 1));
    assert_eq!(counts(&rig, "to"), (1, 0));
}

#[test]
fn a_message_that_keeps_its_id_when_moved_is_taken_off_the_unread_count_once() {
    let rig = Rig::new(Placement::Direct);
    rig.run(&Script::new(two_folders_listed()), &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let read = rig.message(from, "x");
    read_here(&rig, read);
    let origin = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(read, &storage.message_location(read).unwrap().unwrap());
        storage.move_messages(&[read], to, false).unwrap();
        origin
    };
    rig.queue(Op::Move {
        items: vec![origin],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: false,
        quiet: false,
    });

    // Another unread message there shows a count that is one too low.
    let script = Script::new([
        Action::Move("x", "from", "to", Err(put_off())),
        Action::FlagsFailure(put_off()),
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 1),
        ]),
        Action::Delta("from", Some("f"), delta(vec![], "f", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(counts(&rig, "from"), (1, 1));
    assert_eq!(counts(&rig, "to"), (2, 1));
}

#[test]
fn a_message_marked_read_and_then_copied_is_taken_off_the_unread_count_once() {
    let rig = Rig::new(Placement::Direct);
    rig.run(&Script::new(two_folders_listed()), &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let read = rig.message(from, "x");
    read_here(&rig, read);
    let (origin, copy) = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(read, &storage.message_location(read).unwrap().unwrap());
        let copies = storage.copy_messages(&[read], to, false).unwrap();
        (origin, copies.first().unwrap().1.id)
    };
    rig.queue(Op::Copy {
        to,
        items: vec![ops::Copied::new(origin, copy)],
    });

    // Another unread message there shows a count that is one too low.
    let script = Script::new([
        Action::Copy("x", "to", Err(put_off())),
        Action::FlagsFailure(put_off()),
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 1),
        ]),
        Action::Delta("from", Some("f"), delta(vec![], "f", false, false)),
        Action::Delta("to", Some("t"), delta(vec![], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(counts(&rig, "from"), (2, 1));
    assert_eq!(counts(&rig, "to"), (2, 1));
}

#[test]
fn a_folder_marked_read_before_a_deletion_that_was_given_up_is_read_on_the_server() {
    let rig = Rig::new(Placement::Pending);
    rig.run(&Script::new(two_folders_listed()), &FULL).unwrap();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    move_here(&rig, rig.message(from, "x"), to);
    rig.shared.lock().unwrap().mark_mailbox_read(from).unwrap();
    rig.queue(Op::StoreMarkRead {
        mailbox: from,
        known: vec!["m".to_owned()],
    });
    delete_here(&rig, from);

    let script = Script::new([
        Action::Move("x", "from", "to", Err(refusal())),
        Action::Unread("from", 1000, Ok(vec!["m", "x"])),
        Action::MarkRead(vec!["m", "x"], Ok(())),
        Action::Folders(vec![
            folder("from", "Old", None, 2),
            folder("to", "Other", None, 0),
        ]),
    ]);
    rig.run(&script, &Scope::Only(vec![])).unwrap_err();
    script.assert_done();
    assert_eq!(rig.mailbox("from").mailbox.path, ["Old"]);
    assert!(queue_is_empty(&rig));
}

/// Deletes a folder here, and queues its deletion.
fn delete_here(rig: &Rig, mailbox: MailboxId) {
    let mut storage = rig.shared.lock().unwrap();
    let stored = storage.mailbox(mailbox).unwrap().unwrap();
    ops::deletion(&mut *storage, &stored)
        .unwrap()
        .enqueue(&mut storage, rig.account, 1000)
        .unwrap();
    storage.delete_mailbox(mailbox).unwrap();
}

/// The folders "top", "mid" in it, "low" in that with the message "m", and
/// "to" and "else" beside them.
fn nested() -> Vec<RemoteFolder> {
    vec![
        folder("top", "Top", None, 0),
        folder("mid", "Mid", Some("top"), 0),
        folder("low", "Low", Some("mid"), 1),
        folder("to", "Other", None, 0),
        folder("else", "Else", None, 0),
    ]
}

/// Lists [`nested`].
fn list_nested(rig: &Rig) {
    let script = Script::new([
        Action::Folders(nested()),
        Action::Delta("top", None, delta(vec![], "t", false, false)),
        Action::Delta("mid", None, delta(vec![], "m", false, false)),
        Action::Delta("low", None, delta(vec![item("m", 20)], "l", false, false)),
        Action::Delta("to", None, delta(vec![], "o", false, false)),
        Action::Delta("else", None, delta(vec![], "e", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
}

/// Lists [`nested`], moves "m" to "to" here and then deletes `deleted`.
fn leave_nested(rig: &Rig, deleted: &[&str]) {
    list_nested(rig);
    let low = rig.mailbox("low").mailbox.id;
    move_here(rig, rig.message(low, "m"), rig.mailbox("to").mailbox.id);
    for remote in deleted {
        delete_here(rig, rig.mailbox(remote).mailbox.id);
    }
}

#[test]
fn no_folder_is_deleted_around_a_message_whose_move_out_of_it_was_refused() {
    // The last deletes a folder whose own folder is still shown here.
    for deleted in [
        &["else", "low", "mid", "top"][..],
        &["else", "low", "top"],
        &["else", "top"],
    ] {
        let rig = Rig::new(Placement::Pending);
        leave_nested(&rig, deleted);
        let script = Script::new([
            Action::Move("m", "low", "to", Err(refusal())),
            // What has nothing to do with it is still deleted.
            Action::DeleteFolder("else"),
            Action::Folders(nested().into_iter().filter(|at| at.id != "else").collect()),
        ]);
        assert!(
            matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal()),
            "{deleted:?}"
        );
        script.assert_done();
        assert!(queue_is_empty(&rig), "{deleted:?}");
        for remote in ["top", "mid", "low"] {
            rig.mailbox(remote);
        }
    }
}

#[test]
fn no_folder_is_deleted_around_a_message_whose_move_out_of_it_was_put_off() {
    for deleted in [&["low", "mid", "top"][..], &["top"]] {
        let rig = Rig::new(Placement::Pending);
        leave_nested(&rig, deleted);
        let script = Script::new([Action::Move("m", "low", "to", Err(put_off()))]);
        rig.run(&script, &Scope::Only(vec![])).unwrap();
        script.assert_done();
        let waiting = rig.shared.lock().unwrap().queued_ops(rig.account).unwrap();
        assert_eq!(waiting.len(), deleted.len() + 1, "{deleted:?}");

        // They go once the message has left.
        let mut actions = vec![Action::Move("m", "low", "to", Ok("moved"))];
        actions.extend(deleted.iter().map(|remote| match *remote {
            "low" => Action::DeleteFolder("low"),
            "mid" => Action::DeleteFolder("mid"),
            _ => Action::DeleteFolder("top"),
        }));
        actions.push(Action::Folders(vec![folder("to", "Other", None, 1)]));
        let script = Script::new(actions);
        rig.run(&script, &Scope::Only(vec![])).unwrap();
        script.assert_done();
        assert!(queue_is_empty(&rig), "{deleted:?}");
    }
}

#[test]
fn a_deletion_an_older_version_queued_lets_no_folder_be_deleted_around_a_message_that_stays() {
    let rig = Rig::new(Placement::Pending);
    leave_nested(&rig, &[]);
    for remote in ["low", "top"] {
        let mailbox = rig.mailbox(remote).mailbox.id;
        rig.queue(Op::DeleteMailbox {
            remote: remote.to_owned(),
            mailbox: Some(mailbox),
            uid_validity: None,
            above: None,
            container: false,
        });
        rig.shared.lock().unwrap().delete_mailbox(mailbox).unwrap();
    }
    let script = Script::new([
        Action::Move("m", "low", "to", Err(refusal())),
        Action::Folders(nested()),
    ]);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(queue_is_empty(&rig));
}

#[test]
fn a_deletion_an_older_version_queued_waits_for_a_move_that_was_put_off() {
    let rig = Rig::new(Placement::Pending);
    leave_nested(&rig, &[]);
    let mid = rig.mailbox("mid").mailbox.id;
    rig.queue(Op::DeleteMailbox {
        remote: "mid".to_owned(),
        mailbox: None,
        uid_validity: None,
        above: None,
        container: false,
    });
    rig.shared.lock().unwrap().delete_mailbox(mid).unwrap();
    let script = Script::new([Action::Move("m", "low", "to", Err(put_off()))]);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    let waiting = rig.shared.lock().unwrap().queued_ops(rig.account).unwrap();
    assert_eq!(waiting.len(), 2);
}

#[test]
fn a_gmail_label_is_deleted_whatever_stays_in_the_one_nested_in_it() {
    let rig = Rig::new(Placement::Direct);
    let gmail = ServerSettings::Gmail(fluxmail_proto::GmailSettings::default());
    rig.shared
        .lock()
        .unwrap()
        .set_account_settings(rig.account, &gmail)
        .unwrap();
    leave_nested(&rig, &["low", "top"]);
    let script = Script::new([
        Action::Move("m", "low", "to", Err(refusal())),
        Action::DeleteFolder("top"),
        Action::Folders(nested().into_iter().filter(|at| at.id != "top").collect()),
    ]);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(queue_is_empty(&rig));
}

/// Puts a folder under `parent` as `name` here, with those below it, and
/// queues that.
fn move_folder_here(rig: &Rig, remote: &str, parent: Option<&str>, name: &str) {
    let stored = rig.mailbox(remote);
    let parent = parent.map(|parent| rig.mailbox(parent));
    let mut storage = rig.shared.lock().unwrap();
    let above = parent.as_ref().map(|parent| parent.mailbox.id);
    ops::renaming(&mut *storage, &stored, above, name)
        .unwrap()
        .enqueue(&mut storage, rig.account, 1000)
        .unwrap();
    let mut path = parent
        .as_ref()
        .map(|parent| parent.mailbox.path.clone())
        .unwrap_or_default();
    path.push(name.to_owned());
    for below in storage.mailboxes(Some(rig.account)).unwrap() {
        let Some(rest) = below
            .mailbox
            .path
            .strip_prefix(stored.mailbox.path.as_slice())
        else {
            continue;
        };
        let update = MailboxUpdate {
            path: Some([path.as_slice(), rest].concat()),
            parent_remote: (below.mailbox.id == stored.mailbox.id)
                .then(|| parent.as_ref().map(|parent| parent.remote.clone())),
            ..MailboxUpdate::default()
        };
        storage.update_mailbox(below.mailbox.id, &update).unwrap();
    }
}

/// Runs a round that ends with a refusal and leaves nothing queued.
fn refused_round(rig: &Rig, actions: Vec<Action>) {
    let script = Script::new(actions);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(queue_is_empty(rig));
}

/// [`nested`] without the folder "else".
fn nested_without_else() -> Action {
    Action::Folders(nested().into_iter().filter(|at| at.id != "else").collect())
}

#[test]
fn no_folder_is_deleted_around_a_folder_whose_move_out_of_it_was_refused() {
    for (moved, name, deleted) in [
        ("mid", "Mid", &["else", "top"][..]),
        ("low", "Low", &["else", "mid", "top"]),
        ("low", "Low", &["else", "top"]),
    ] {
        let rig = Rig::new(Placement::Pending);
        list_nested(&rig);
        let mail = rig.message(rig.mailbox("low").mailbox.id, "m");
        move_folder_here(&rig, moved, None, name);
        for remote in deleted {
            delete_here(&rig, rig.mailbox(remote).mailbox.id);
        }
        refused_round(
            &rig,
            vec![
                Action::RenameFolder(moved, None, name, Err(refusal())),
                // What has nothing to do with it is still deleted.
                Action::DeleteFolder("else"),
                nested_without_else(),
            ],
        );
        for (remote, path) in [
            ("top", &["Top"][..]),
            ("mid", &["Top", "Mid"]),
            ("low", &["Top", "Mid", "Low"]),
        ] {
            assert_eq!(rig.mailbox(remote).mailbox.path, path, "{deleted:?}");
        }
        assert_eq!(rig.message(rig.mailbox("low").mailbox.id, "m"), mail);
    }
}

#[test]
fn a_folder_made_in_one_whose_move_was_refused_is_kept_with_it() {
    let rig = Rig::new(Placement::Pending);
    list_nested(&rig);
    move_folder_here(&rig, "mid", None, "Mid");
    let mid = rig.mailbox("mid").mailbox.id;
    let path = vec!["Mid".to_owned(), "New".to_owned()];
    let made = rig
        .shared
        .lock()
        .unwrap()
        .insert_mailbox(
            rig.account,
            &crate::MailboxRecord {
                remote: ops::placeholder_remote(&path),
                path,
                role: MailboxRole::Other,
                subscribed: true,
                selectable: true,
                parent_remote: Some("mid".to_owned()),
            },
        )
        .unwrap()
        .mailbox
        .id;
    rig.queue(Op::CreateMailbox {
        mailbox: made,
        parent: Some(mid),
        name: "New".to_owned(),
        role: None,
    });
    delete_here(&rig, rig.mailbox("top").mailbox.id);

    let mut listed = nested();
    listed.push(folder("new", "New", Some("mid"), 0));
    refused_round(
        &rig,
        vec![
            Action::RenameFolder("mid", None, "Mid", Err(refusal())),
            Action::CreateFolder(Some("mid"), "New", "new"),
            Action::Folders(listed),
        ],
    );
    let new = rig.mailbox("new").mailbox;
    assert_eq!(new.id, made);
    assert_eq!(new.path, ["Top", "Mid", "New"]);
}

#[test]
fn a_new_folder_does_not_take_over_one_that_is_stored_or_to_be_deleted() {
    for deleted in [false, true] {
        let rig = Rig::new(Placement::Pending);
        let script = Script::new(two_folders_listed());
        rig.run(&script, &FULL).unwrap();
        script.assert_done();
        let from = rig.mailbox("from").mailbox.id;
        // "Old" makes room for a new folder of its name, but on the server
        // it still has that name when the new one is to be made.
        move_folder_here(&rig, "from", None, "New");
        let path = vec!["Old".to_owned()];
        let made = rig
            .shared
            .lock()
            .unwrap()
            .insert_mailbox(
                rig.account,
                &crate::MailboxRecord {
                    remote: ops::placeholder_remote(&path),
                    path: path.clone(),
                    role: MailboxRole::Other,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id;
        rig.queue(Op::CreateMailbox {
            mailbox: made,
            parent: None,
            name: "Old".to_owned(),
            role: None,
        });
        let create = Action::CreateFolder(None, "Old", "from");
        let other = || folder("to", "Other", None, 0);
        let next = if deleted {
            delete_here(&rig, from);
            refused_round(
                &rig,
                vec![
                    create,
                    Action::DeleteFolder("from"),
                    Action::Folders(vec![other()]),
                ],
            );
            vec![Action::Folders(vec![other()])]
        } else {
            refused_round(
                &rig,
                vec![
                    Action::RenameFolder("from", None, "New", Err(refusal())),
                    create,
                ],
            );
            vec![
                Action::Folders(vec![folder("from", "Old", None, 3), other()]),
                Action::Delta(
                    "from",
                    Some("f"),
                    delta(vec![item("n", 30)], "f2", false, false),
                ),
            ]
        };
        let named: Vec<_> = rig
            .shared
            .lock()
            .unwrap()
            .mailboxes(Some(rig.account))
            .unwrap()
            .into_iter()
            .filter(|stored| stored.mailbox.path == path)
            .map(|stored| stored.mailbox.id)
            .collect();
        let kept = if deleted { vec![] } else { vec![from] };
        assert_eq!(named, kept, "deleted {deleted}");

        // The rounds after that sync as ever.
        let script = Script::new(next.into_iter().chain([Action::Delta(
            "to",
            Some("t"),
            delta(vec![], "t", false, false),
        )]));
        rig.run(&script, &FULL).unwrap();
        script.assert_done();
        assert_eq!(holds(&rig, from, "m"), !deleted);
        assert_eq!(holds(&rig, from, "n"), !deleted);
    }
}

#[test]
fn no_folder_is_deleted_before_a_folder_has_moved_out_of_it() {
    let offline = || RemoteError::new(RemoteErrorKind::Unreachable, "connection lost");
    for (moved, name, deleted) in [
        ("mid", "Mid", &["top"][..]),
        ("low", "Low", &["mid", "top"]),
    ] {
        for (error, goes_on) in [(put_off(), true), (offline(), false)] {
            let rig = Rig::new(Placement::Pending);
            list_nested(&rig);
            move_folder_here(&rig, moved, None, name);
            for remote in deleted {
                delete_here(&rig, rig.mailbox(remote).mailbox.id);
            }
            let script = Script::new([Action::RenameFolder(moved, None, name, Err(error))]);
            assert_eq!(rig.run(&script, &Scope::Only(vec![])).is_ok(), goes_on);
            script.assert_done();
            let waiting = rig.shared.lock().unwrap().queued_ops(rig.account).unwrap();
            assert_eq!(waiting.len(), deleted.len() + 1);

            // They go once the folder has left.
            let mut actions = vec![Action::RenameFolder(moved, None, name, Ok(()))];
            actions.extend(deleted.iter().map(|remote| match *remote {
                "mid" => Action::DeleteFolder("mid"),
                _ => Action::DeleteFolder("top"),
            }));
            actions.push(Action::Folders(vec![folder("low", "Low", None, 1)]));
            let script = Script::new(actions);
            rig.run(&script, &Scope::Only(vec![])).unwrap();
            script.assert_done();
            assert!(queue_is_empty(&rig));
        }
    }
}

#[test]
fn a_folder_deleted_before_the_server_moved_it_still_counts_as_in_its_old_place() {
    // Its own move is no longer sent, so it stays in "top" on the server.
    let moved_and_deleted = |rig: &Rig, leave: &dyn Fn()| {
        list_nested(rig);
        move_folder_here(rig, "mid", None, "Mid");
        leave();
        for remote in ["mid", "top"] {
            delete_here(rig, rig.mailbox(remote).mailbox.id);
        }
    };

    let rig = Rig::new(Placement::Pending);
    moved_and_deleted(&rig, &|| move_folder_here(&rig, "low", None, "Low"));
    refused_round(
        &rig,
        vec![
            Action::RenameFolder("low", None, "Low", Err(refusal())),
            Action::Folders(nested()),
        ],
    );

    let rig = Rig::new(Placement::Pending);
    moved_and_deleted(&rig, &|| {
        let low = rig.mailbox("low").mailbox.id;
        move_here(&rig, rig.message(low, "m"), rig.mailbox("to").mailbox.id);
    });
    refused_round(
        &rig,
        vec![
            Action::Move("m", "low", "to", Err(refusal())),
            Action::Folders(nested()),
        ],
    );
}

#[test]
fn a_folder_is_deleted_with_one_in_it_that_was_not_to_leave() {
    let rig = Rig::new(Placement::Pending);
    list_nested(&rig);
    move_folder_here(&rig, "low", Some("mid"), "Lower");
    delete_here(&rig, rig.mailbox("top").mailbox.id);
    refused_round(
        &rig,
        vec![
            Action::RenameFolder("low", Some("mid"), "Lower", Err(refusal())),
            Action::DeleteFolder("top"),
            Action::Folders(vec![folder("to", "Other", None, 0)]),
        ],
    );
}

#[test]
fn a_folder_move_an_older_version_queued_keeps_all_folders_but_labels_when_refused() {
    for labels in [false, true] {
        let rig = Rig::new(Placement::Pending);
        if labels {
            let gmail = ServerSettings::Gmail(fluxmail_proto::GmailSettings::default());
            rig.shared
                .lock()
                .unwrap()
                .set_account_settings(rig.account, &gmail)
                .unwrap();
        }
        list_nested(&rig);
        rig.queue(Op::RenameMailbox {
            mailbox: rig.mailbox("mid").mailbox.id,
            parent: None,
            name: "Mid".to_owned(),
            was: vec!["Top".to_owned(), "Mid".to_owned()],
            left: None,
            uid_validity: None,
        });
        delete_here(&rig, rig.mailbox("top").mailbox.id);
        let mut actions = vec![Action::RenameFolder("mid", None, "Mid", Err(refusal()))];
        if labels {
            actions.push(Action::DeleteFolder("top"));
        }
        actions.push(Action::Folders(nested()));
        refused_round(&rig, actions);
    }
}

#[test]
fn a_gmail_label_is_deleted_when_one_nested_in_it_cannot_be_moved_out() {
    let rig = Rig::new(Placement::Direct);
    let gmail = ServerSettings::Gmail(fluxmail_proto::GmailSettings::default());
    rig.shared
        .lock()
        .unwrap()
        .set_account_settings(rig.account, &gmail)
        .unwrap();
    list_nested(&rig);
    move_folder_here(&rig, "mid", None, "Mid");
    delete_here(&rig, rig.mailbox("top").mailbox.id);
    refused_round(
        &rig,
        vec![
            Action::RenameFolder("mid", None, "Mid", Err(refusal())),
            Action::DeleteFolder("top"),
            Action::Folders(nested().into_iter().filter(|at| at.id != "top").collect()),
        ],
    );
}

/// Moves "a" and "b" from another account, the first `count` of them, and
/// says whether the originals are still here once the round is over. The
/// move is given up while "a" is sent when `given_up`.
fn originals_after_a_transfer(count: usize, given_up: bool) -> Vec<bool> {
    let rig = Rig::new(Placement::Pending);
    rig.shared
        .lock()
        .unwrap()
        .set_account_settings(
            rig.account,
            &ServerSettings::Graph(GraphSettings::default()),
        )
        .unwrap();
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 2),
            folder("from", "From", None, 2),
        ]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 10), item("b", 20)], "i", false, false),
        ),
        Action::Delta(
            "from",
            None,
            delta(vec![item("a0", 10), item("b0", 20)], "f", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let from = rig.mailbox("from").mailbox.id;
    let sources: Vec<_> = [("a", "a0"), ("b", "b0")]
        .into_iter()
        .take(count)
        .map(|(copy, source)| ops::Sourced {
            copy: rig.message(inbox, copy),
            source: rig.message(from, source),
        })
        .collect();
    let copies: Vec<_> = sources.iter().map(|sourced| sourced.copy).collect();
    for &copy in &copies {
        rig.shared
            .lock()
            .unwrap()
            .set_message_body(copy, RAW.to_vec(), "text".to_owned())
            .unwrap();
    }
    rig.queue(Op::Append {
        mailbox: inbox,
        items: copies,
        sources,
        started: None,
    });
    let append = |id, date| Action::Append {
        folder: "in",
        raw: RAW.to_vec(),
        flags: MessageFlags::default(),
        received: Some(date),
        id,
    };
    let mut actions = Vec::new();
    if given_up {
        let mut storage = rig.fixture.storage.clone();
        let account = rig.account;
        actions.push(Action::DuringImport(Box::new(move || {
            let id = storage.queued_ops(account).unwrap()[0].id;
            assert!(storage.discard_op(id).unwrap());
        })));
    }
    actions.push(append("sent-a", 10));
    if !given_up && count == 2 {
        actions.push(append("sent-b", 20));
    }
    let script = Script::new(actions);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert!(holds(&rig, inbox, "sent-a"));
    // What was not sent is not shown any more.
    assert!(!holds(&rig, inbox, "b") || count == 1);
    assert_eq!(queue_is_empty(&rig), given_up);
    ["a0", "b0"]
        .into_iter()
        .take(count)
        .map(|source| holds(&rig, from, source))
        .collect()
}

#[test]
fn a_move_given_up_while_its_message_is_sent_leaves_the_originals() {
    assert_eq!(originals_after_a_transfer(1, true), [true]);
    assert_eq!(originals_after_a_transfer(2, true), [true, true]);
    assert_eq!(originals_after_a_transfer(2, false), [false, false]);
}

fn from_and_to() -> Action {
    Action::Folders(vec![
        folder("from", "Inbox", None, 1),
        folder("to", "Other", None, 1),
    ])
}

/// Queues the move of `m` from one folder to another that holds it too, where
/// the two became one here.
fn queue_merged_move(rig: &Rig) -> (MailboxId, MailboxId) {
    let script = Script::new([
        from_and_to(),
        Action::Delta("from", None, delta(vec![item("m", 1)], "f", false, false)),
        Action::Delta("to", None, delta(vec![item("m", 1)], "t", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    let from = rig.mailbox("from").mailbox.id;
    let to = rig.mailbox("to").mailbox.id;
    let moved = rig.message(from, "m");
    let origin = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(moved, &storage.message_location(moved).unwrap().unwrap());
        // The copy at `to` took its place.
        storage.delete_messages(&[moved]).unwrap();
        origin
    };
    rig.queue(Op::Move {
        items: vec![origin],
        to,
        add_keywords: vec![],
        remove_keywords: vec![],
        can_cancel: false,
        quiet: false,
    });
    (from, to)
}

/// The folder a change was taken from, listed anew with `m` in it.
fn from_listed_anew() -> [Action; 3] {
    [
        from_and_to(),
        Action::Delta("from", Some("f"), delta(vec![], "f2", false, false)),
        Action::Delta("from", None, delta(vec![item("m", 1)], "f3", false, false)),
    ]
}

#[test]
fn a_refused_move_whose_message_is_never_answered_for_ends_with_a_new_listing() {
    for kind in [RemoteErrorKind::Unreachable, RemoteErrorKind::Deferred] {
        let rig = Rig::new(Placement::Direct);
        let (from, to) = queue_merged_move(&rig);
        let attempt = || {
            [
                Action::Move("m", "from", "to", Err(refusal())),
                Action::Unanswered("from", "m", RemoteError::new(kind, "backend error")),
            ]
        };
        for _ in 0..super::replay::LOOKUP_ATTEMPTS {
            // The rest of the round goes on.
            let script = Script::new(attempt().into_iter().chain([from_and_to()]));
            rig.run(&script, &Scope::Only(vec![])).unwrap();
            script.assert_done();
            assert!(!queue_is_empty(&rig));
            assert_eq!(rig.mailbox("from").sync_state.as_deref(), Some("f"));
        }
        let script = Script::new(attempt().into_iter().chain(from_listed_anew()));
        assert!(
            matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
        );
        script.assert_done();
        assert!(queue_is_empty(&rig));
        assert!(holds(&rig, from, "m") && holds(&rig, to, "m"));
    }
}

#[test]
fn a_move_given_up_ends_though_the_server_does_not_answer_for_its_message() {
    let rig = Rig::new(Placement::Direct);
    let (from, to) = queue_merged_move(&rig);
    {
        let mut storage = rig.shared.lock().unwrap();
        let queued = storage.queued_ops(rig.account).unwrap();
        assert!(storage.discard_op(queued.first().unwrap().id).unwrap());
    }
    let unanswered = Action::Unanswered(
        "from",
        "m",
        RemoteError::new(RemoteErrorKind::Unreachable, "backend error"),
    );
    let script = Script::new([unanswered].into_iter().chain(from_listed_anew()));
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert!(queue_is_empty(&rig));
    assert!(holds(&rig, from, "m") && holds(&rig, to, "m"));
}

#[test]
fn a_refused_flag_change_is_undone_though_the_server_does_not_answer_for_its_message() {
    for kind in [RemoteErrorKind::Unreachable, RemoteErrorKind::Deferred] {
        let rig = Rig::new(Placement::Pending);
        let folders = || Action::Folders(vec![folder("in", "Inbox", None, 1)]);
        let unanswered = || Action::Unanswered("in", "a", RemoteError::new(kind, "backend error"));
        let labelled = |flags| RemoteItem {
            keywords: vec!["Work".to_owned()],
            flags,
            ..item("a", 2)
        };
        let flagged = MessageFlags {
            flagged: true,
            ..MessageFlags::default()
        };
        let script = Script::new([
            folders(),
            Action::Delta(
                "in",
                None,
                delta(vec![labelled(MessageFlags::default())], "s1", false, false),
            ),
            Action::FlagsFailure(refusal()),
            Action::FlagsFailure(refusal()),
            unanswered(),
            folders(),
            Action::Delta(
                "in",
                Some("s1"),
                delta(vec![item("new", 3)], "s2", false, false),
            ),
            unanswered(),
            // The change is not sent again, only the message asked for.
            Action::Delta("in", Some("s2"), delta(vec![], "s3", false, false)),
            unanswered(),
            Action::Delta("in", Some("s3"), delta(vec![], "s4", false, false)),
            Action::Item("in", "a", Ok(Some(labelled(flagged)))),
        ]);
        rig.run(&script, &FULL).unwrap();
        let inbox = rig.mailbox("in").mailbox.id;
        let message = rig.message(inbox, "a");
        read_here(&rig, message);
        rig.shared
            .lock()
            .unwrap()
            .set_keywords(&[(message, vec!["Mine".to_owned()])], true)
            .unwrap();
        let now = || {
            let storage = rig.shared.lock().unwrap();
            assert!(storage.dirty_messages(rig.account).unwrap().is_empty());
            let location = storage.message_location(message).unwrap().unwrap();
            (location.flags, location.keywords)
        };
        let work = vec!["Work".to_owned()];
        let only = Scope::Only(vec![inbox]);

        // The refused change is reported once the round is done.
        assert!(matches!(rig.run(&script, &only), Err(Error::Remote(error)) if error.is_refusal()));
        assert!(holds(&rig, inbox, "new"));
        assert_eq!(now(), (MessageFlags::default(), work.clone()));

        rig.run(&script, &only).unwrap();
        assert_eq!(now(), (MessageFlags::default(), work.clone()));
        rig.run(&script, &only).unwrap();
        script.assert_done();
        assert_eq!(now(), (flagged, work));
        assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s4"));
    }
}

#[test]
fn a_refused_deletion_is_taken_back_though_the_body_cannot_be_fetched() {
    let rig = Rig::new(Placement::Pending);
    let folders = || Action::Folders(vec![folder("in", "Inbox", None, 1)]);
    let script = Script::new([
        folders(),
        Action::Delta("in", None, delta(vec![item("a", 2)], "s1", false, false)),
        Action::Destroy("in", vec!["a"], Err(refusal())),
        Action::RawFailure(
            "a",
            RemoteError::new(RemoteErrorKind::Unreachable, "backend error"),
        ),
        Action::Item("in", "a", Ok(Some(item("a", 2)))),
        folders(),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    let origin = {
        let mut storage = rig.shared.lock().unwrap();
        let origin = Origin::of(
            message,
            &storage.message_location(message).unwrap().unwrap(),
        );
        storage.delete_messages(&[message]).unwrap();
        origin
    };
    rig.queue(Op::Delete {
        items: vec![origin],
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(queue_is_empty(&rig));
    assert!(holds(&rig, inbox, "a"));
}

/// A move the server refuses and whose message it cannot name for now is
/// taken back in a later round.
fn takes_a_move_back_later(placement: Placement, passing: &RemoteError) {
    let rig = Rig::new(placement);
    let (from, to) = queue_merged_move(&rig);
    let mut actions = vec![
        Action::Move("m", "from", "to", Err(refusal())),
        Action::Item("from", "m", Err(passing.clone())),
    ];
    // What is put off does not end the round.
    actions.extend((passing.kind == RemoteErrorKind::Deferred).then(from_and_to));
    let script = Script::new(actions);
    let _passes = rig.run(&script, &Scope::Only(vec![]));
    script.assert_done();
    assert!(!queue_is_empty(&rig));
    // The folder is not listed anew for it.
    assert_eq!(rig.mailbox("from").sync_state.as_deref(), Some("f"));

    let script = Script::new([
        Action::Move("m", "from", "to", Err(refusal())),
        Action::Item("from", "m", Ok(Some(item("m", 1)))),
        from_and_to(),
    ]);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(queue_is_empty(&rig));
    assert!(holds(&rig, from, "m") && holds(&rig, to, "m"));
    assert_eq!(rig.mailbox("from").sync_state.as_deref(), Some("f"));
}

#[test]
fn a_graph_move_is_taken_back_once_the_message_can_be_looked_up() {
    let offline = RemoteError::new(RemoteErrorKind::Unreachable, "offline");
    takes_a_move_back_later(Placement::Pending, &offline);
    takes_a_move_back_later(Placement::Pending, &put_off());
}

#[test]
fn a_refused_flag_change_waits_while_the_server_throttles() {
    let rig = Rig::new(Placement::Direct);
    let folders = || Action::Folders(vec![folder("in", "Inbox", None, 1)]);
    let throttled = RemoteError::new(RemoteErrorKind::RateLimited, "slow down");
    let script = Script::new([
        folders(),
        Action::Delta("in", None, delta(vec![item("a", 2)], "s1", false, false)),
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item("in", "a", Err(throttled)),
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item("in", "a", Ok(Some(item("a", 2)))),
        folders(),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    read_here(&rig, message);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::RateLimited)
    );
    assert!(is_seen(&rig, message));
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s1"));

    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(!is_seen(&rig, message));
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s1"));
}

#[test]
fn a_refused_change_to_a_message_that_is_gone_removes_that_message_only() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 2), item("old", 1)], "s1", false, false),
        ),
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item("in", "a", Ok(None)),
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    read_here(&rig, rig.message(inbox, "a"));
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    assert!(!holds(&rig, inbox, "a") && holds(&rig, inbox, "old"));
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s1"));
}

#[test]
fn listing_a_folder_anew_keeps_the_mail_below_the_listed_window() {
    let rig = Rig::new(Placement::Direct);
    let folders = || Action::Folders(vec![folder("in", "Inbox", None, 5)]);
    let stored = ["m5", "m4", "m3", "m2", "m1"];
    let listed = stored
        .iter()
        .zip((1..=5).rev())
        .map(|(id, date)| item(id, date))
        .collect();
    let script = Script::new([
        folders(),
        Action::Delta("in", None, delta(listed, "s1", false, false)),
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item(
            "in",
            "m1",
            Err(RemoteError::new(RemoteErrorKind::Unsupported, "no lookup")),
        ),
        folders(),
        Action::Delta("in", Some("s1"), delta(vec![], "s2", false, false)),
        Action::Delta(
            "in",
            None,
            delta(vec![item("m5", 5), item("m3", 3)], "s3", false, false),
        ),
        Action::Item("in", "m4", Ok(None)),
        Action::Item("in", "m2", Ok(Some(item("m2", 2)))),
        Action::Item("in", "m1", Ok(Some(item("m1", 1)))),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let oldest = rig.message(inbox, "m1");
    rig.shared
        .lock()
        .unwrap()
        .set_message_body(oldest, RAW.to_vec(), "text".to_owned())
        .unwrap();
    read_here(&rig, oldest);
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![inbox])), Err(Error::Remote(error)) if error.is_refusal())
    );
    script.assert_done();
    let gone: Vec<_> = stored
        .into_iter()
        .filter(|id| !holds(&rig, inbox, id))
        .collect();
    assert_eq!(gone, ["m4"]);
    assert_eq!(rig.message(inbox, "m1"), oldest);
    assert_eq!(
        rig.shared
            .lock()
            .unwrap()
            .message_body(oldest)
            .unwrap()
            .as_deref(),
        Some(RAW)
    );
}

#[test]
fn a_message_a_new_listing_left_out_stays_until_the_server_says_it_is_gone() {
    let mut rig = Rig::new(Placement::Direct);
    let failing = |kind| Err(RemoteError::new(kind, "no answer"));
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 3)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![item("c", 3), item("b", 2), item("a", 1)],
                "s1",
                false,
                false,
            ),
        ),
        Action::Delta(
            "in",
            Some("s1"),
            delta(vec![item("c", 3)], "s2", false, true),
        ),
        // One without an answer does not hold back the next.
        Action::Item("in", "b", failing(RemoteErrorKind::Deferred)),
        Action::Item("in", "a", Ok(Some(item("a", 1)))),
        Action::Delta(
            "in",
            Some("s2"),
            delta(vec![item("d", 4)], "s3", false, false),
        ),
        Action::Item("in", "b", failing(RemoteErrorKind::RateLimited)),
        Action::Delta("in", Some("s3"), delta(vec![], "s4", false, false)),
        Action::Item("in", "b", Ok(None)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let only = Scope::Only(vec![inbox]);
    rig.run(&script, &only).unwrap();
    assert!(holds(&rig, inbox, "a") && holds(&rig, inbox, "b"));

    rig.restart();
    rig.run(&script, &only).unwrap();
    assert!(holds(&rig, inbox, "b") && holds(&rig, inbox, "d"));

    rig.run(&script, &only).unwrap();
    script.assert_done();
    assert!(!holds(&rig, inbox, "b") && holds(&rig, inbox, "a"));
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s4"));
}

#[test]
fn a_change_that_could_not_be_read_is_asked_for_until_the_server_gives_it() {
    let mut rig = Rig::new(Placement::Direct);
    let read = |id: &str, date| RemoteItem {
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        ..item(id, date)
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("b", 2), item("a", 1)], "s1", false, false),
        ),
        // The state can stay the same, and a message can be unknown here.
        Action::Delta(
            "in",
            Some("s1"),
            Delta {
                recheck: vec!["a".to_owned(), "elsewhere".to_owned()],
                ..delta(vec![], "s1", false, false)
            },
        ),
        Action::Item(
            "in",
            "a",
            Err(RemoteError::new(RemoteErrorKind::Protocol, "HTTP 400")),
        ),
        Action::Delta("in", Some("s1"), delta(vec![], "s2", false, false)),
        Action::Item("in", "a", Ok(Some(read("a", 1)))),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let only = Scope::Only(vec![inbox]);
    rig.run(&script, &only).unwrap();

    rig.restart();
    rig.run(&script, &only).unwrap();
    script.assert_done();
    let a = rig.message(inbox, "a");
    let location = rig.shared.lock().unwrap().message_location(a).unwrap();
    assert!(location.unwrap().flags.seen);
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("s2"));
}

#[test]
fn a_message_the_server_gives_in_part_keeps_its_answered_and_forwarded_marks() {
    let rig = Rig::new(Placement::Direct);
    let marked = MessageFlags {
        answered: true,
        forwarded: true,
        ..MessageFlags::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![RemoteItem {
                    flags: marked,
                    ..item("a", 1)
                }],
                "s1",
                false,
                false,
            ),
        ),
        Action::Delta(
            "in",
            Some("s1"),
            Delta {
                bare: vec!["a".to_owned()],
                ..delta(
                    vec![RemoteItem {
                        flags: MessageFlags {
                            seen: true,
                            ..MessageFlags::default()
                        },
                        ..item("a", 1)
                    }],
                    "s2",
                    false,
                    false,
                )
            },
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    script.assert_done();
    let a = rig.message(inbox, "a");
    let location = rig.shared.lock().unwrap().message_location(a).unwrap();
    assert_eq!(
        location.unwrap().flags,
        MessageFlags {
            seen: true,
            ..marked
        }
    );
}

#[test]
fn a_search_hit_no_delta_tells_of_is_asked_for_until_a_listing_names_it() {
    let mut rig = Rig::new(Placement::Pending);
    let criteria = SearchCriteria {
        subject: Some("hit".to_owned()),
        ..SearchCriteria::default()
    };
    let folders = || Action::Folders(vec![folder("in", "Inbox", None, 3)]);
    let quiet = || {
        Action::Delta(
            "in",
            Some("partial-1"),
            delta(vec![], "partial-1", false, false),
        )
    };
    let read = || RemoteItem {
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        ..item("old", 2)
    };
    let script = Script::new([
        folders(),
        Action::Delta(
            "in",
            None,
            delta(vec![item("new", 30)], "partial-1", false, false),
        ),
        Action::Search(
            "in",
            criteria.clone(),
            vec![item("new", 30), item("old", 2), item("gone", 1)],
        ),
        folders(),
        quiet(),
        Action::Item("in", "old", Ok(Some(item("old", 2)))),
        Action::Item("in", "gone", Ok(None)),
        // Asked for again: what it was told once does not last.
        folders(),
        quiet(),
        Action::Item("in", "old", Ok(Some(read()))),
        folders(),
        Action::Delta(
            "in",
            Some("partial-1"),
            delta(vec![read()], "partial-2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    rig.driver(&script)
        .serve(
            &rig.ctx(),
            &Request::Search {
                approval: None,
                mailboxes: vec![inbox],
                criteria,
                limit: 3,
            },
        )
        .unwrap();
    assert!(holds(&rig, inbox, "old") && holds(&rig, inbox, "gone"));

    rig.restart();
    rig.run(&script, &FULL).unwrap();
    assert!(holds(&rig, inbox, "old") && !holds(&rig, inbox, "gone"));

    rig.run(&script, &FULL).unwrap();
    let old = rig.message(inbox, "old");
    let location = rig.shared.lock().unwrap().message_location(old).unwrap();
    assert!(location.unwrap().flags.seen);

    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    assert_eq!(rig.mailbox("in").sync_state.as_deref(), Some("partial-2"));
}

#[test]
fn a_message_found_gone_when_it_is_opened_leaves_with_the_next_sync() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 1)], "s1", false, false)),
        Action::RawGone("a"),
        Action::Delta("in", Some("s1"), delta(vec![], "s1", false, false)),
        Action::Item("in", "a", Ok(None)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let id = rig.message(inbox, "a");
    let location = rig.shared.lock().unwrap().message_location(id).unwrap();
    let request = Request::Body {
        id,
        location: location.unwrap(),
    };
    assert!(matches!(
        rig.driver(&script).serve(&rig.ctx(), &request),
        Err(Error::MessageGone(gone)) if gone == id
    ));
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    script.assert_done();
    assert!(!holds(&rig, inbox, "a"));
}

#[test]
fn a_message_marked_unread_after_its_folder_was_read_stays_unread() {
    let rig = Rig::new(Placement::Direct);
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    let mut changed = item("a", 10);
    changed.flags = starred;
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 10), item("b", 20)], "i1", false, false),
        ),
        // Put off, it would undo a change sent before it.
        Action::Unread("in", 1000, Err(put_off())),
        Action::Delta("in", Some("i1"), delta(vec![changed], "i2", false, false)),
        Action::Unread("in", 1000, Ok(vec!["a", "b"])),
        Action::MarkRead(vec!["a", "b"], Ok(())),
        Action::Flags(vec![RemoteEdit {
            id: "a".to_owned(),
            flags: starred,
            edits: FlagEdits {
                flags: MessageFlags {
                    seen: true,
                    ..MessageFlags::default()
                },
                ..FlagEdits::default()
            },
        }]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    rig.shared.lock().unwrap().mark_mailbox_read(inbox).unwrap();
    rig.queue(Op::StoreMarkRead {
        mailbox: inbox,
        known: vec!["a".to_owned(), "b".to_owned()],
    });
    rig.shared
        .lock()
        .unwrap()
        .set_flags(&[(message, MessageFlags::default())], true)
        .unwrap();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    assert!(!is_seen(&rig, message));
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert!(!is_seen(&rig, message) && is_seen(&rig, rig.message(inbox, "b")));
}

#[test]
fn a_flag_changed_back_during_an_upload_is_sent_once_the_message_is_there() {
    let mut rig = Rig::new(Placement::Pending);
    let imported = RemoteItem {
        message_id: Some("m@example.com".to_owned()),
        ..item("a", 1_700_000_000)
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![imported.clone()], "s1", false, false),
        ),
        // Uploaded as read.
        Action::AppendFailure(RemoteError::new(
            RemoteErrorKind::Unreachable,
            "response lost",
        )),
        Action::Search(
            "in",
            SearchCriteria {
                since: Some(1_700_000_000),
                before: Some(1_700_000_001),
                ..SearchCriteria::default()
            },
            vec![RemoteItem {
                id: "stored".to_owned(),
                ..imported
            }],
        ),
        Action::Flags(vec![RemoteEdit {
            id: "stored".to_owned(),
            flags: MessageFlags::default(),
            edits: FlagEdits {
                flags: MessageFlags {
                    seen: true,
                    ..MessageFlags::default()
                },
                ..FlagEdits::default()
            },
        }]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let message = rig.message(inbox, "a");
    rig.shared
        .lock()
        .unwrap()
        .set_message_body(message, RAW.to_vec(), "text".to_owned())
        .unwrap();
    read_here(&rig, message);
    rig.queue(Op::Append {
        mailbox: inbox,
        items: vec![message],
        sources: Vec::new(),
        started: None,
    });
    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unreachable)
    );
    rig.shared
        .lock()
        .unwrap()
        .set_flags(&[(message, MessageFlags::default())], true)
        .unwrap();
    rig.restart();
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert_eq!(rig.message(inbox, "stored"), message);
}

#[test]
fn abandoning_a_store_search_discards_the_reply_and_never_asks_the_next_folder() {
    let rig = Rig::new(Placement::Direct);
    let approval = crate::driver::SearchApproval::default();
    let stop = approval.abandon.clone();
    let criteria = SearchCriteria::default();
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            folder("other", "Other", None, 0),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta("other", None, delta(vec![], "o", false, false)),
        Action::DuringSearch(Box::new(move || stop.abandon())),
        Action::Search("in", criteria.clone(), vec![item("private", 1)]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let request = Request::Search {
        approval: Some(approval),
        mailboxes: vec![inbox, rig.mailbox("other").mailbox.id],
        criteria,
        limit: 10,
    };
    assert!(matches!(
        rig.driver(&script).serve(&rig.ctx(), &request),
        Err(Error::SearchStopped)
    ));
    assert!(!holds(&rig, inbox, "private"));
    script.assert_done();
}

#[test]
fn a_checked_store_search_stops_before_the_next_folder_when_the_first_times_out() {
    use crate::driver::{SearchApproval, SearchTarget};

    let rig = Rig::new(Placement::Direct);
    let settings = ServerSettings::Graph(GraphSettings::default());
    rig.fixture
        .storage
        .clone()
        .set_account_settings(rig.account, &settings)
        .unwrap();
    let approval = SearchApproval {
        target: Some(Arc::new(SearchTarget {
            account: rig.account,
            address: fluxmail_proto::EmailAddress::parse("ada@example.com").unwrap(),
            settings,
        })),
        ..SearchApproval::default()
    };
    let expires = approval.expired.clone();
    let criteria = SearchCriteria {
        subject: Some("report".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            folder("other", "Other", None, 0),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta("other", None, delta(vec![], "o", false, false)),
        Action::DuringSearch(Box::new(move || expires.abandon())),
        Action::Search("in", criteria.clone(), vec![]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let request = Request::Search {
        approval: Some(approval),
        mailboxes: vec![
            rig.mailbox("in").mailbox.id,
            rig.mailbox("other").mailbox.id,
        ],
        criteria,
        limit: 10,
    };
    assert!(matches!(
        rig.driver(&script).serve(&rig.ctx(), &request),
        Err(Error::FetchTimedOut)
    ));
    script.assert_done();
}

#[test]
fn checked_store_search_cannot_store_an_answer_after_the_delegated_mailbox_changes() {
    use crate::driver::{SearchApproval, SearchTarget};

    let rig = Rig::new(Placement::Direct);
    let settings = ServerSettings::Graph(GraphSettings::default());
    let mut storage = rig.fixture.storage.clone();
    let account = rig.account;
    storage.set_account_settings(account, &settings).unwrap();
    let approval = SearchApproval {
        target: Some(Arc::new(SearchTarget {
            account,
            address: fluxmail_proto::EmailAddress::parse("ada@example.com").unwrap(),
            settings,
        })),
        ..SearchApproval::default()
    };
    let criteria = SearchCriteria {
        subject: Some("report".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::DuringSearch(Box::new(move || {
            let other = ServerSettings::Graph(GraphSettings {
                mailbox: Some(fluxmail_proto::EmailAddress::parse("team@example.com").unwrap()),
            });
            storage.set_account_settings(account, &other).unwrap();
        })),
        Action::Search("in", criteria.clone(), vec![item("private", 1)]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let request = Request::Search {
        approval: Some(approval),
        mailboxes: vec![inbox],
        criteria,
        limit: 10,
    };
    let result = rig.driver(&script).serve(&rig.ctx(), &request);
    script.assert_done();
    assert!(!holds(&rig, inbox, "private"));
    assert!(matches!(result, Err(Error::SearchTargetChanged)));
}

#[test]
fn a_throttled_search_answers_with_what_it_found() {
    let rig = Rig::new(Placement::Direct);
    let quota = || RemoteError::new(RemoteErrorKind::RateLimited, "quota");
    let criteria = SearchCriteria {
        subject: Some("a".to_owned()),
        ..SearchCriteria::default()
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            folder("other", "Other", None, 0),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta("other", None, delta(vec![], "o", false, false)),
        Action::Search("in", criteria.clone(), vec![item("a", 1)]),
        Action::SearchFailure(quota()),
        Action::SearchFailure(quota()),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let request = Request::Search {
        approval: None,
        mailboxes: vec![inbox, rig.mailbox("other").mailbox.id],
        criteria,
        limit: 10,
    };
    let mut driver = rig.driver(&script);
    let Reply::Hits { found, .. } = driver.serve(&rig.ctx(), &request).unwrap() else {
        panic!("expected hits")
    };
    assert_eq!(
        found.iter().map(|hit| hit.id).collect::<Vec<_>>(),
        [rig.message(inbox, "a")]
    );
    // Nothing found is no answer: the person learns why.
    assert!(
        matches!(driver.serve(&rig.ctx(), &request), Err(Error::Remote(error)) if error.kind == RemoteErrorKind::RateLimited)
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
    let mut driver = crate::driver::connect(&ctx).unwrap().live;
    let listen = driver.listener().unwrap();
    driver.hang_up();
    assert!(crate::idle::start(&shared, account, &signals, listen).is_some());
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
    let mut driver = crate::driver::connect(&ctx).unwrap().live;
    let listen = driver.listener().unwrap();
    driver.hang_up();
    assert!(crate::idle::start(&shared, account, &signals, listen).is_some());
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
    let driver = crate::driver::connect(&ctx).unwrap().live;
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
fn a_copy_that_is_the_same_object_goes_only_when_the_server_says_so() {
    // Another folder still holds the message: the copy there stays.
    assert!(copy_outlives_its_original(vec!["mail"]));
    // The server has nothing left of it.
    assert!(!copy_outlives_its_original(vec![]));
}

/// Copies a message to another folder under its own id, deletes the original
/// for good, which leaves `stayed` on the server, and says whether the copy
/// is still here.
fn copy_outlives_its_original(stayed: Vec<&'static str>) -> bool {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            folder("other", "Other", None, 0),
        ]),
        Action::Delta("in", None, delta(vec![item("mail", 20)], "i", false, false)),
        Action::Delta("other", None, delta(vec![], "o", false, false)),
        Action::Copy("mail", "other", Ok("mail")),
        Action::Destroy("in", vec!["mail"], Ok(stayed)),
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
    script.assert_done();
    let location = rig.shared.lock().unwrap().message_location(copy).unwrap();
    location.is_some()
}

#[test]
fn a_message_deleted_before_its_folder_is_deleted_from_that_folder() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Old", None, 1)]),
        Action::Delta("in", None, delta(vec![item("mail", 20)], "i", false, false)),
        Action::Destroy("in", vec!["mail"], Err(put_off())),
    ]);
    rig.run(&script, &FULL).unwrap();
    let mailbox = rig.mailbox("in").mailbox.id;
    let id = rig.message(mailbox, "mail");
    let origin = {
        let storage = rig.shared.lock().unwrap();
        Origin::of(id, &storage.message_location(id).unwrap().unwrap())
    };
    rig.queue(Op::Delete {
        items: vec![origin],
    });
    delete_here(&rig, mailbox);
    // The request names the folder that is gone.
    rig.run(&script, &Scope::Only(vec![])).unwrap();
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
fn a_strangers_mail_is_stored_as_held_and_is_no_news() {
    let rig = Rig::new(Placement::Pending);
    let from = |mut item: RemoteItem, address: &str| {
        item.from = Some(fluxmail_proto::Correspondent {
            name: None,
            address: address.to_owned(),
        });
        item
    };
    let mut read = from(item("read", 21), "eve@stranger.example");
    read.flags.seen = true;
    let unread = from(item("unread", 20), "eve@stranger.example");
    let known = from(item("known", 22), "grace@example.org");
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(
                vec![from(item("first", 10), "grace@example.org")],
                "i1",
                false,
                false,
            ),
        ),
        Action::Delta(
            "in",
            Some("i1"),
            delta(vec![unread, read, known], "i2", false, false),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    rig.shared
        .lock()
        .unwrap()
        .set_sender_screening(Some(15))
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let events = rig.shared.subscribe();

    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    let events: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let known = rig.message(inbox, "known");
    assert_eq!(news(&events), [(rig.account, vec![known])]);
    let storage = rig.shared.lock().unwrap();
    let mut held = vec![
        rig_id(&storage, inbox, "unread"),
        rig_id(&storage, inbox, "read"),
    ];
    held.sort_unstable();
    assert_eq!(storage.held_messages().unwrap(), held);
    for event in &events {
        if let Event::MessagesUpserted(rows) = event {
            assert!(
                rows.iter().all(|row| held.contains(&row.id)
                    == (row.screening == fluxmail_proto::Screening::Held)),
                "{rows:?}"
            );
        }
    }
    script.assert_done();
}

#[test]
fn new_mail_marks_what_a_person_wrote_as_the_primary_view_lists_it() {
    let rig = Rig::new(Placement::Pending);
    let from = |id: &str, date: i64, address: &str| {
        let mut item = item(id, date);
        item.from = Some(fluxmail_proto::Correspondent {
            name: None,
            address: address.to_owned(),
        });
        item
    };
    let person = from("person", 20, "grace@example.org");
    let mut offer = from("offer", 21, "shop@example.org");
    offer.unsubscribe_hint = Some(fluxmail_proto::UnsubscribeHint::OneClick);
    let notice = from("notice", 22, "noreply@example.org");
    // Gmail's own label decides over the sender, either way.
    let mut labelled = from("labelled", 23, "notifications@example.org");
    labelled.keywords = vec!["CATEGORY_PERSONAL".to_owned()];
    let mut promoted = from("promoted", 24, "grace@example.org");
    promoted.keywords = vec!["CATEGORY_PROMOTIONS".to_owned()];
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
        Action::Delta(
            "in",
            Some("i1"),
            delta(
                vec![person, offer, notice, labelled, promoted],
                "i2",
                false,
                false,
            ),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    // A VIP's mail need not be personal, nor a person be a VIP.
    rig.shared
        .lock()
        .unwrap()
        .set_vip_senders(&["noreply@example.org".to_owned()])
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let events = rig.shared.subscribe();

    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    let (all, vips, mut people) = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::NewMail {
                messages,
                vip,
                personal,
                ..
            } => Some((messages, vip, personal)),
            _ => None,
        })
        .unwrap();
    assert_eq!(all.len(), 5);
    assert_eq!(vips, [rig.message(inbox, "notice")]);
    let mut expected = vec![rig.message(inbox, "person"), rig.message(inbox, "labelled")];
    expected.sort_unstable();
    people.sort_unstable();
    assert_eq!(people, expected);
    let mut listed: Vec<MessageId> = rig
        .shared
        .lock()
        .unwrap()
        .messages(
            MessageScope::View(fluxmail_proto::MailView::Category(
                fluxmail_proto::MailCategory::Primary,
            )),
            None,
            10,
        )
        .unwrap()
        .into_iter()
        .map(|message| message.id)
        .collect();
    listed.sort_unstable();
    assert_eq!(people, listed);
    script.assert_done();
}

fn rig_id(storage: &Locked<'_>, mailbox: MailboxId, remote: &str) -> MessageId {
    storage
        .refs_by_remote(mailbox, &[remote.to_owned()])
        .unwrap()[0]
        .id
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
        Action::Item("in", "first", Ok(None)),
        Action::Item("in", "fresh", Ok(None)),
        Action::Item("in", "read", Ok(None)),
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

#[test]
fn older_mail_that_changed_is_stored_without_being_news() {
    let rig = Rig::new(Placement::Direct);
    let mut changed = delta(vec![item("old", 5), item("new", 20)], "i2", false, false);
    changed.arrived = vec!["new".to_owned()];
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", 10)], "i1", false, false),
        ),
        Action::Delta("in", Some("i1"), changed),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let events = rig.shared.subscribe();

    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    script.assert_done();
    let round: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let new = rig.message(inbox, "new");
    assert_eq!(news(&round), [(rig.account, vec![new])]);
    assert_eq!(rig.signals.take_arrivals(), [new]);
    // Stored all the same.
    rig.message(inbox, "old");
}

#[test]
fn new_mail_a_search_stored_before_its_delta_is_still_news() {
    let rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        subject: Some("match".to_owned()),
        ..SearchCriteria::default()
    };
    let now = rig.fixture.clock.now();
    let old = item("old", now - 86_400);
    let new = item("new", now);
    // A delta that calls both arrived: a server may say so of mail that was
    // moved away and back.
    let next = delta(vec![old.clone(), new.clone()], "s2", false, false);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", now - 60)], "s1", false, false),
        ),
        Action::Search("in", criteria.clone(), vec![new.clone(), old]),
        Action::Delta("in", Some("s1"), next),
        Action::Delta("in", Some("s2"), delta(vec![new], "s3", false, false)),
    ]);
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    driver
        .sync(&ctx, &FULL, &mut |_| ControlFlow::Continue(()))
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let events = rig.shared.subscribe();
    let request = Request::Search {
        approval: None,
        mailboxes: vec![inbox],
        criteria,
        limit: 10,
    };
    driver.serve(&ctx, &request).unwrap();
    let new = rig.message(inbox, "new");
    let drain = || std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    assert!(news(&drain()).is_empty(), "the sync tells of it");

    // A new connection has to tell of it all the same.
    drop(driver);
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    assert_eq!(news(&drain()), [(rig.account, vec![new])]);
    assert_eq!(rig.signals.take_arrivals(), [new]);

    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();

    script.assert_done();
    assert!(news(&drain()).is_empty(), "nothing is news twice");
    assert!(rig.signals.take_arrivals().is_empty());
}

#[test]
fn older_mail_a_request_loaded_is_not_news_when_a_delta_lists_it() {
    let rig = Rig::new(Placement::Direct);
    let now = rig.fixture.clock.now();
    let mut read = item("old", now - 86_400);
    read.flags.seen = true;
    // A JMAP server without `queryChanges` calls a message whose flags alone
    // changed arrived while the engine is to say whether it holds it.
    let unread = item("old", now - 86_400);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", now - 60)], "s1", false, false),
        ),
        Action::Older("in", "first", vec![read]),
        Action::Delta("in", Some("s1"), delta(vec![unread], "s2", false, false)),
    ]);
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    driver
        .sync(&ctx, &FULL, &mut |_| ControlFlow::Continue(()))
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let request = Request::Older {
        mailbox: inbox,
        count: 1,
    };
    driver.serve(&ctx, &request).unwrap();
    let events = rig.shared.subscribe();

    driver
        .sync(&ctx, &Scope::Only(vec![inbox]), &mut |_| {
            ControlFlow::Continue(())
        })
        .unwrap();

    script.assert_done();
    let round: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(news(&round).is_empty());
    assert!(rig.signals.take_arrivals().is_empty());
}

#[test]
fn a_delta_forgets_the_mail_a_request_stored_that_it_did_not_report() {
    let rig = Rig::new(Placement::Direct);
    let criteria = SearchCriteria {
        subject: Some("match".to_owned()),
        ..SearchCriteria::default()
    };
    let now = rig.fixture.clock.now();
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("first", now - 60)], "s1", false, false),
        ),
        Action::Search("in", criteria.clone(), vec![item("found", now)]),
        Action::Delta("in", Some("s1"), delta(vec![], "s2", false, false)),
        // Moved out and back between two rounds: news to nobody.
        Action::Delta(
            "in",
            Some("s2"),
            delta(vec![item("found", now)], "s3", false, false),
        ),
    ]);
    let mut driver = rig.driver(&script);
    let ctx = rig.ctx();
    driver
        .sync(&ctx, &FULL, &mut |_| ControlFlow::Continue(()))
        .unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let request = Request::Search {
        approval: None,
        mailboxes: vec![inbox],
        criteria,
        limit: 10,
    };
    driver.serve(&ctx, &request).unwrap();
    let events = rig.shared.subscribe();

    for _ in 0..2 {
        driver
            .sync(&ctx, &Scope::Only(vec![inbox]), &mut |_| {
                ControlFlow::Continue(())
            })
            .unwrap();
    }

    script.assert_done();
    let rounds: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(news(&rounds).is_empty());
    assert!(rig.signals.take_arrivals().is_empty());
}

/// A Gmail account whose message `mail` has the labels Work and Work/Sub.
fn labeled() -> (Rig, MessageId) {
    let rig = Rig::new(Placement::Direct);
    rig.fixture
        .storage
        .clone()
        .set_account_settings(rig.account, &gmail_pubsub_settings())
        .unwrap();
    let mut mail = item("mail", 10);
    mail.keywords = vec!["Work".to_owned(), "Work/Sub".to_owned()];
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            folder("work", "Work", None, 0),
            folder("sub", "Sub", Some("work"), 0),
        ]),
        Action::Delta("in", None, delta(vec![mail], "i", false, false)),
        Action::Delta("work", None, delta(vec![], "w", false, false)),
        Action::Delta("sub", None, delta(vec![], "s", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    let mail = rig.message(rig.mailbox("in").mailbox.id, "mail");
    (rig, mail)
}

#[test]
fn a_label_renamed_elsewhere_is_renamed_on_the_stored_messages() {
    let (rig, mail) = labeled();
    let events = rig.shared.subscribe();
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 1),
            folder("work", "Job", None, 0),
            folder("sub", "Sub", Some("work"), 0),
        ]),
        Action::Delta("in", Some("i"), delta(vec![], "i", false, false)),
        Action::Delta("work", Some("w"), delta(vec![], "w", false, false)),
        Action::Delta("sub", Some("s"), delta(vec![], "s", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    script.assert_done();
    let keywords = |rows: &[MessageSummary]| {
        rows.iter()
            .find(|row| row.id == mail)
            .map(|row| row.keywords.clone())
    };
    let stored = rig.shared.lock().unwrap().summaries(&[mail]).unwrap();
    assert_eq!(keywords(&stored).unwrap(), ["Job", "Job/Sub"]);
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(event, Event::MessagesUpserted(rows) if keywords(&rows) == keywords(&stored))
        }),
        "the change is announced"
    );
}

#[test]
fn a_label_renamed_here_is_renamed_on_the_stored_messages_once_the_server_has() {
    let (rig, mail) = labeled();
    let work = rig.mailbox("work").mailbox.id;
    for (remote, path) in [("work", vec!["Job"]), ("sub", vec!["Job", "Sub"])] {
        let path = path.into_iter().map(str::to_owned).collect();
        let id = rig.mailbox(remote).mailbox.id;
        rig.shared
            .lock()
            .unwrap()
            .update_mailbox(
                id,
                &MailboxUpdate {
                    path: Some(path),
                    ..MailboxUpdate::default()
                },
            )
            .unwrap();
    }
    rig.queue(Op::RenameMailbox {
        mailbox: work,
        parent: None,
        name: "Job".to_owned(),
        was: vec!["Work".to_owned()],
        left: Some(Vec::new()),
        uid_validity: None,
    });
    let script = Script::new([Action::RenameFolder("work", None, "Job", Ok(()))]);
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    let stored = rig.shared.lock().unwrap().summaries(&[mail]).unwrap();
    assert_eq!(stored[0].keywords, ["Job", "Job/Sub"]);
}

fn put_off() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Deferred, "try again later")
}

/// Makes the folder `name` here, at the top level, and queues its creation.
fn create_here(rig: &Rig, name: &str) -> MailboxId {
    let path = vec![name.to_owned()];
    let made = rig
        .shared
        .lock()
        .unwrap()
        .insert_mailbox(
            rig.account,
            &crate::MailboxRecord {
                remote: ops::placeholder_remote(&path),
                path,
                role: MailboxRole::Other,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    rig.queue(Op::CreateMailbox {
        mailbox: made,
        parent: None,
        name: name.to_owned(),
        role: None,
    });
    made
}

#[test]
fn a_folder_made_though_the_server_failed_is_adopted_not_listed_twice() {
    let rig = Rig::new(Placement::Direct);
    let inbox = || folder("in", "Inbox", None, 0);
    let script = Script::new([
        Action::Folders(vec![inbox()]),
        Action::Delta("in", None, delta(vec![], "s1", false, false)),
        Action::CreateFolderFailure(failed()),
        // The round goes on without listing the folders.
        Action::Delta(
            "in",
            Some("s1"),
            delta(vec![item("a", 1)], "s2", false, false),
        ),
        // Rounds that would list nothing do not use the wait up.
        Action::CreateFolderFailure(failed()),
        Action::CreateFolderFailure(failed()),
        Action::CreateFolderFailure(failed()),
        // Nor does "not now" tell that the first try made nothing.
        Action::CreateFolderFailure(put_off()),
        Action::Delta("in", Some("s2"), delta(vec![], "s2", false, false)),
        // The next one is answered with the folder that was made.
        Action::CreateFolder(None, "New", "new"),
        Action::Folders(vec![inbox(), folder("new", "New", None, 0)]),
        Action::Delta("in", Some("s2"), delta(vec![], "s3", false, false)),
        Action::Delta("new", None, delta(vec![], "n1", false, false)),
    ]);
    let mut driver = rig.driver(&script);
    rig.round(&mut driver);
    let made = create_here(&rig, "New");
    // That it was throttled before does not make it less likely to be there.
    {
        let mut storage = rig.shared.lock().unwrap();
        let queued = storage.queued_ops(rig.account).unwrap()[0].id;
        for _ in 0..3 {
            storage.fail_op(queued, "HTTP 429").unwrap();
        }
    }

    rig.round(&mut driver);
    rig.message(rig.mailbox("in").mailbox.id, "a");
    assert!(driver.unsynced().unwrap().listing, "it is made up for");
    for _ in 0..3 {
        driver
            .sync(&rig.ctx(), &Scope::Only(vec![]), &mut |_| {
                ControlFlow::Continue(())
            })
            .unwrap();
    }
    rig.round(&mut driver);
    rig.round(&mut driver);

    script.assert_done();
    assert!(driver.unsynced().is_none());
    assert_eq!(rig.mailbox("new").mailbox.id, made);
    assert!(queue_is_empty(&rig));
}

/// Stores a message to be imported into `mailbox`, as an import does, and
/// queues its upload.
fn import_here(rig: &Rig, mailbox: MailboxId, message_id: Option<&str>) -> MessageId {
    let message = crate::NewMessage {
        pending: true,
        subject: "imported".to_owned(),
        date: 1_700_000_000,
        raw: Some(RAW.to_vec()),
        links: crate::ThreadLinks {
            message_id: message_id.map(str::to_owned),
            ..crate::ThreadLinks::default()
        },
        ..crate::NewMessage::default()
    };
    let id = rig
        .shared
        .lock()
        .unwrap()
        .insert_messages(mailbox, vec![message])
        .unwrap()
        .added[0]
        .id;
    rig.queue(Op::Append {
        mailbox,
        items: vec![id],
        sources: Vec::new(),
        started: None,
    });
    id
}

#[test]
fn an_import_stored_though_the_server_failed_is_neither_doubled_nor_news() {
    let rig = Rig::new(Placement::Pending);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 0)]);
    let stored = RemoteItem {
        message_id: Some("m@example.com".to_owned()),
        ..item("stored", 1_700_000_000)
    };
    let lookup = |found| {
        Action::Search(
            "in",
            SearchCriteria {
                since: Some(1_700_000_000),
                before: Some(1_700_000_001),
                ..SearchCriteria::default()
            },
            found,
        )
    };
    let script = Script::new([
        inbox(),
        Action::Delta("in", None, delta(vec![], "s1", false, false)),
        // The server stored it, and says that it failed: its folder is not
        // synced before the next round looked for it.
        Action::AppendFailure(failed()),
        inbox(),
        lookup(vec![stored.clone()]),
        inbox(),
        Action::Delta("in", Some("s1"), delta(vec![stored], "s2", false, false)),
    ]);
    rig.run(&script, &FULL).unwrap();
    let mailbox = rig.mailbox("in").mailbox.id;
    let message = import_here(&rig, mailbox, Some("m@example.com"));
    let events = rig.shared.subscribe();

    let mut driver = rig.driver(&script);
    rig.round(&mut driver);
    let unsynced = driver.unsynced().unwrap();
    assert_eq!(
        (unsynced.listing, unsynced.mailboxes),
        (false, vec![mailbox])
    );
    rig.round(&mut driver);

    script.assert_done();
    assert!(driver.unsynced().is_none());
    assert_eq!(rig.message(mailbox, "stored"), message);
    let rows = rig
        .shared
        .lock()
        .unwrap()
        .refs_by_remote(mailbox, &["stored".to_owned()])
        .unwrap();
    assert_eq!(rows.len(), 1);
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(news(&events).is_empty());
}

#[test]
fn an_import_that_never_gets_through_does_not_keep_new_mail_away_for_good() {
    let rig = Rig::new(Placement::Pending);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 0)]);
    let mut actions = vec![
        inbox(),
        Action::Delta("in", None, delta(vec![], "s1", false, false)),
    ];
    for _ in 0..4 {
        actions.extend([Action::AppendFailure(failed()), inbox()]);
    }
    actions.push(Action::Delta(
        "in",
        Some("s1"),
        delta(vec![item("new", 1)], "s2", false, false),
    ));
    let script = Script::new(actions);
    rig.run(&script, &FULL).unwrap();
    let mailbox = rig.mailbox("in").mailbox.id;
    import_here(&rig, mailbox, None);

    let mut driver = rig.driver(&script);
    for _ in 0..4 {
        rig.round(&mut driver);
    }

    script.assert_done();
    rig.message(mailbox, "new");
}

#[test]
fn an_identity_listing_the_server_failed_at_is_tried_again() {
    let rig = Rig::new(Placement::Pending);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 0)]);
    let script = Script::new([
        inbox(),
        Action::IdentitiesFailure(failed()),
        Action::Delta("in", None, delta(vec![], "s1", false, false)),
        inbox(),
        Action::Delta("in", Some("s1"), delta(vec![], "s1", false, false)),
    ]);
    let mut driver = rig.driver(&script);

    rig.round(&mut driver);
    assert!(driver.unsynced().unwrap().listing);
    rig.round(&mut driver);

    script.assert_done();
    assert!(driver.unsynced().is_none());
}

/// JMAP answers for each message, and says of one that failed only that it
/// is to be tried again.
#[test]
fn a_change_the_server_puts_off_does_not_hold_back_its_batch() {
    let rig = Rig::new(Placement::Direct);
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 2)]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 1), item("b", 1)], "s1", false, false),
        ),
        Action::FlagsFailure(put_off()),
        Action::FlagsFailure(put_off()),
        Action::Flags(vec![RemoteEdit {
            id: "b".to_owned(),
            flags: seen,
            edits: FlagEdits {
                flags: seen,
                ..FlagEdits::default()
            },
        }]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let [a, b] = ["a", "b"].map(|name| rig.message(inbox, name));
    read_here(&rig, a);
    read_here(&rig, b);

    rig.run(&script, &Scope::Only(vec![])).unwrap();

    script.assert_done();
    let waiting = rig
        .shared
        .lock()
        .unwrap()
        .dirty_messages(rig.account)
        .unwrap();
    assert_eq!(waiting.iter().map(|item| item.id).collect::<Vec<_>>(), [a]);
}

#[test]
fn changes_the_server_always_fails_at_do_not_hold_back_the_others() {
    let rig = Rig::new(Placement::Direct);
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let taken = |id: &str| {
        Action::Flags(vec![RemoteEdit {
            id: id.to_owned(),
            flags: seen,
            edits: FlagEdits {
                flags: seen,
                ..FlagEdits::default()
            },
        }])
    };
    let names = ["a", "b", "c", "d", "e"];
    let mut actions = vec![
        Action::Folders(vec![folder("in", "Inbox", None, 5)]),
        Action::Delta(
            "in",
            None,
            delta(
                names.iter().map(|name| item(name, 1)).collect(),
                "s1",
                false,
                false,
            ),
        ),
    ];
    // All five, then the first three on their own: the server, it seems.
    actions.extend(std::iter::repeat_with(|| Action::FlagsFailure(failed())).take(4));
    // Those go last next time.
    actions.extend([Action::FlagsFailure(failed()), taken("d"), taken("e")]);
    actions.extend(std::iter::repeat_with(|| Action::FlagsFailure(failed())).take(3));
    let script = Script::new(actions);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let messages = names.map(|name| rig.message(inbox, name));
    for id in messages {
        read_here(&rig, id);
    }

    let mut driver = rig.driver(&script);
    for _ in 0..2 {
        driver
            .sync(&rig.ctx(), &Scope::Only(vec![]), &mut |_| {
                ControlFlow::Continue(())
            })
            .unwrap();
    }

    script.assert_done();
    let waiting = rig
        .shared
        .lock()
        .unwrap()
        .dirty_messages(rig.account)
        .unwrap();
    let waiting: Vec<_> = waiting.iter().map(|item| item.id).collect();
    assert_eq!(waiting, messages[..3]);
}

#[test]
fn a_message_stored_without_its_details_gets_them_when_asked_for_again() {
    let rig = Rig::new(Placement::Pending);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 2)]);
    let root = RemoteItem {
        message_id: Some("root@example.com".to_owned()),
        ..item("root", 10)
    };
    let bare = RemoteItem {
        message_id: Some("reply@example.com".to_owned()),
        size: 0,
        ..item("reply", 20)
    };
    let full = RemoteItem {
        size: 42,
        in_reply_to: vec!["root@example.com".to_owned()],
        references: vec!["root@example.com".to_owned()],
        list_id: Some("list.example.com".to_owned()),
        unsubscribe_hint: Some(fluxmail_proto::UnsubscribeHint::Web),
        ..bare.clone()
    };
    let script = Script::new([
        inbox(),
        Action::Delta("in", None, delta(vec![root], "s1", false, false)),
        inbox(),
        Action::Delta(
            "in",
            Some("s1"),
            Delta {
                bare: vec!["reply".to_owned()],
                recheck: vec!["reply".to_owned()],
                ..delta(vec![bare], "s2", false, false)
            },
        ),
        Action::Item("in", "reply", Ok(Some(full))),
    ]);
    rig.run(&script, &FULL).unwrap();
    let mailbox = rig.mailbox("in").mailbox.id;
    let root = rig.message(mailbox, "root");
    let events = rig.shared.subscribe();

    rig.run(&script, &FULL).unwrap();

    script.assert_done();
    let reply = rig.message(mailbox, "reply");
    let storage = rig.shared.lock().unwrap();
    let rows = storage.summaries(&[root, reply]).unwrap();
    assert_eq!(rows[1].size, 42);
    assert_eq!(rows[1].list_id.as_deref(), Some("list.example.com"));
    assert_eq!(
        rows[1].unsubscribe_hint,
        Some(fluxmail_proto::UnsubscribeHint::Web)
    );
    assert_eq!(rows[1].thread, rows[0].thread);
    let links = storage.message_links(reply).unwrap().unwrap();
    assert_eq!(links.in_reply_to, ["root@example.com"]);
    drop(storage);
    let filed = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
        matches!(event, Event::MessagesUpserted(upserted)
            if upserted.iter().any(|row| row.id == reply && row.thread == rows[0].thread))
    });
    assert!(filed, "the change of thread is announced");
}

/// Until its details are read a reply is not filed by its subject: it may
/// name another conversation. A new listing of the folder has them as well.
#[test]
fn a_reply_without_its_details_joins_no_conversation_by_its_subject() {
    let rig = Rig::new(Placement::Pending);
    let inbox = || Action::Folders(vec![folder("in", "Inbox", None, 3)]);
    let named = |id: &str, subject: &str, at: i64| RemoteItem {
        message_id: Some(format!("{id}@example.com")),
        subject: subject.to_owned(),
        size: 42,
        ..item(id, at)
    };
    let bare = |id: &str, at: i64| RemoteItem {
        size: 0,
        ..named(id, "Re: Invoice", at)
    };
    let naming = RemoteItem {
        in_reply_to: vec!["real@example.com".to_owned()],
        ..named("naming", "Re: Invoice", 30)
    };
    let script = Script::new([
        inbox(),
        Action::Delta(
            "in",
            None,
            delta(
                vec![named("real", "Order", 10), named("other", "Invoice", 20)],
                "s1",
                false,
                false,
            ),
        ),
        inbox(),
        Action::Delta(
            "in",
            Some("s1"),
            Delta {
                bare: vec!["naming".to_owned(), "lost".to_owned()],
                ..delta(
                    vec![bare("naming", 30), bare("lost", 40)],
                    "s2",
                    false,
                    false,
                )
            },
        ),
        inbox(),
        Action::Delta(
            "in",
            Some("s2"),
            delta(
                vec![naming, named("lost", "Re: Invoice", 40)],
                "s3",
                false,
                false,
            ),
        ),
    ]);
    rig.run(&script, &FULL).unwrap();
    rig.run(&script, &FULL).unwrap();
    let mailbox = rig.mailbox("in").mailbox.id;
    let messages = ["real", "other", "naming", "lost"].map(|id| rig.message(mailbox, id));
    let threads = || -> Vec<_> {
        let storage = rig.shared.lock().unwrap();
        let rows = storage.summaries(&messages).unwrap();
        rows.iter().map(|row| row.thread).collect()
    };
    let apart: HashSet<_> = threads().into_iter().collect();
    assert_eq!(apart.len(), 4);

    rig.run(&script, &FULL).unwrap();

    script.assert_done();
    let filed = threads();
    assert_eq!(filed[2], filed[0], "by its header");
    assert_eq!(filed[3], filed[1], "by its subject, as it names none");
    assert_ne!(filed[0], filed[1]);
}

#[test]
fn an_operation_the_server_puts_off_holds_up_only_those_that_build_on_it() {
    let rig = Rig::new(Placement::Direct);
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    let mut changed = item("a", 10);
    changed.flags = starred;
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 2),
            folder("other", "Other", None, 1),
        ]),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 10), item("b", 20)], "i1", false, false),
        ),
        Action::Delta(
            "other",
            None,
            delta(vec![item("c", 30)], "o1", false, false),
        ),
        Action::Unread("in", 1000, Err(put_off())),
        Action::Destroy("other", vec!["c"], Ok(vec![])),
        Action::Delta(
            "in",
            Some("i1"),
            delta(vec![changed, item("new", 40)], "i2", false, false),
        ),
        Action::Unread("in", 1000, Ok(vec!["a", "b"])),
        Action::MarkRead(vec!["a", "b"], Ok(())),
        Action::Destroy("in", vec!["b"], Ok(vec![])),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let other = rig.mailbox("other").mailbox.id;
    let a = rig.message(inbox, "a");
    rig.shared.lock().unwrap().mark_mailbox_read(inbox).unwrap();
    rig.queue(Op::StoreMarkRead {
        mailbox: inbox,
        known: Vec::new(),
    });
    for id in [rig.message(inbox, "b"), rig.message(other, "c")] {
        let origin = {
            let mut storage = rig.shared.lock().unwrap();
            let origin = Origin::of(id, &storage.message_location(id).unwrap().unwrap());
            storage.delete_messages(&[id]).unwrap();
            origin
        };
        rig.queue(Op::Delete {
            items: vec![origin],
        });
    }
    let waiting = || {
        rig.shared
            .lock()
            .unwrap()
            .queued_ops(rig.account)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.kind, entry.attempts))
            .collect::<Vec<_>>()
    };

    let mut driver = rig.driver(&script);
    let mut round = |scope: &Scope| {
        driver
            .sync(&rig.ctx(), scope, &mut |_| ControlFlow::Continue(()))
            .unwrap();
        driver.take_refusal().map(|error| error.kind)
    };
    assert_eq!(
        round(&Scope::Only(vec![inbox])),
        Some(RemoteErrorKind::Deferred)
    );
    assert_eq!(
        waiting(),
        [(crate::OpKind::MarkRead, 1), (crate::OpKind::Delete, 0)]
    );
    // New mail came in, and what waits to be sent was not undone.
    rig.message(inbox, "new");
    let stored = rig.shared.lock().unwrap().summaries(&[a]).unwrap();
    assert!(stored[0].flags.seen && stored[0].flags.flagged);
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .refs_by_remote(inbox, &["b".to_owned()])
            .unwrap()
            .is_empty()
    );

    assert_eq!(round(&Scope::Only(vec![])), None);
    assert!(waiting().is_empty());
    script.assert_done();
}

#[test]
fn flags_the_server_puts_off_stay_to_be_sent_while_mail_is_fetched() {
    let rig = Rig::new(Placement::Direct);
    let starred = MessageFlags {
        flagged: true,
        ..MessageFlags::default()
    };
    let mut read = item("a", 10);
    read.flags.seen = true;
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 10)], "i1", false, false)),
        Action::FlagsFailure(put_off()),
        Action::Delta("in", Some("i1"), delta(vec![read], "i2", false, false)),
        Action::Flags(vec![RemoteEdit {
            id: "a".to_owned(),
            flags: MessageFlags {
                seen: true,
                ..starred
            },
            edits: FlagEdits {
                flags: starred,
                ..FlagEdits::default()
            },
        }]),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    let a = rig.message(inbox, "a");
    rig.shared
        .lock()
        .unwrap()
        .set_flags(&[(a, starred)], true)
        .unwrap();
    rig.run(&script, &Scope::Only(vec![inbox])).unwrap();
    rig.run(&script, &Scope::Only(vec![])).unwrap();
    script.assert_done();
    assert!(
        rig.shared
            .lock()
            .unwrap()
            .dirty_messages(rig.account)
            .unwrap()
            .is_empty()
    );
}

/// A started engine over a Gmail or Graph account that `script` serves.
fn started(
    settings: ServerSettings,
    script: &Script,
) -> (Fixture, Engine, async_channel::Receiver<Event>, AccountId) {
    let (fx, engine, events, account) = configured(manual_sync(3), settings, script);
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

/// Like [`started`], with the first round still to come.
fn configured(
    options: EngineOptions,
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
    let engine = Engine::new(services, options);
    let events = engine.subscribe();
    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings,
            secret: None,
        })
        .unwrap();
    (fx, engine, events, account)
}

/// What the account's next round that ends, well or not, leaves it in, with
/// the time it is to be tried again.
fn outcome(events: &async_channel::Receiver<Event>) -> (SyncState, Option<i64>) {
    loop {
        if let Event::SyncStateChanged(sync) = events.recv_blocking().unwrap()
            && matches!(sync.state, SyncState::Idle | SyncState::Failed(_))
        {
            break (sync.state, sync.retry_at);
        }
    }
}

/// Options under which only what is retried syncs on its own, after `base`
/// at first.
fn retrying(base: Duration) -> EngineOptions {
    EngineOptions {
        retry_base: base,
        retry_cap: base * 1000,
        ..manual_sync(3)
    }
}

fn inbox_and_another() -> Action {
    Action::Folders(vec![
        folder("in", "Inbox", None, 1),
        folder("bad", "Other", None, 1),
    ])
}

#[test]
fn a_folder_the_server_failed_at_is_tried_again_on_its_own() {
    let script = Script::new([
        inbox_and_another(),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
        Action::DeltaFailure("bad", failed()),
        // Neither the listing nor the other folder is asked for again.
        Action::DeltaFailure("bad", failed()),
        Action::Delta("bad", None, delta(vec![item("a", 1)], "b1", false, false)),
    ]);
    let (fx, _engine, events, account) = configured(
        retrying(Duration::from_millis(10)),
        ServerSettings::Graph(GraphSettings::default()),
        &script,
    );
    let (state, retry_at) = outcome(&events);
    assert!(matches!(state, SyncState::Failed(_)), "{state:?}");
    assert!(retry_at.is_some());
    while outcome(&events) != (SyncState::Idle, None) {}
    let bad = remote_mailbox(&fx, account, "bad");
    assert!(remote_message(&fx, bad, "a").is_some());
    script.assert_done();
}

#[test]
fn a_folder_listing_the_server_failed_at_is_tried_again() {
    let script = Script::new([
        Action::FoldersFailure(failed()),
        Action::FoldersFailure(failed()),
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
    ]);
    let (fx, _engine, events, account) = configured(
        retrying(Duration::from_millis(10)),
        ServerSettings::Graph(GraphSettings::default()),
        &script,
    );
    let (state, retry_at) = outcome(&events);
    assert!(matches!(state, SyncState::Failed(_)), "{state:?}");
    assert!(retry_at.is_some());
    while outcome(&events) != (SyncState::Idle, None) {}
    remote_mailbox(&fx, account, "in");
    script.assert_done();
}

#[test]
fn the_wait_grows_while_a_folder_keeps_failing() {
    let script = Script::new([
        inbox_and_another(),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
        Action::DeltaFailure("bad", failed()),
        inbox_and_another(),
        Action::Delta("in", Some("i1"), delta(vec![], "i2", false, false)),
        Action::DeltaFailure("bad", failed()),
        inbox_and_another(),
        Action::Delta("in", Some("i2"), delta(vec![], "i3", false, false)),
        Action::DeltaFailure("bad", failed()),
    ]);
    // Long enough for no retry to come within the test.
    let (_fx, engine, events, account) = configured(
        retrying(Duration::from_secs(1000)),
        ServerSettings::Graph(GraphSettings::default()),
        &script,
    );
    let mut due = vec![outcome(&events).1.unwrap()];
    for _ in 0..2 {
        engine
            .execute(Command::Sync {
                account: Some(account),
            })
            .unwrap();
        due.push(outcome(&events).1.unwrap());
    }
    assert!(due[0] < due[1] && due[1] < due[2], "{due:?}");
    script.assert_done();
}

#[test]
fn a_request_throttled_with_a_wait_does_not_sign_in_again_at_once() {
    let throttled = || {
        RemoteError::new(RemoteErrorKind::Unreachable, "slow down")
            .with_retry_after(Duration::from_secs(600))
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 0)]),
        Action::Delta("in", None, delta(vec![], "i1", false, false)),
        Action::FoldersFailure(throttled()),
        // What a second sign-in would be answered with.
        Action::FoldersFailure(throttled()),
    ]);
    let (_fx, engine, events, account) =
        started(ServerSettings::Graph(GraphSettings::default()), &script);
    let signed_in = script.connects();

    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();

    let (state, _) = outcome(&events);
    assert!(matches!(state, SyncState::Failed(_)), "{state:?}");
    assert_eq!(script.connects(), signed_in);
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
                approval: None,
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
fn a_server_search_does_not_repeat_a_message_by_another_copy_on_the_next_page() {
    let criteria = SearchCriteria {
        subject: Some("report".to_owned()),
        ..SearchCriteria::default()
    };
    // The second page asks for the cursor's own second and earlier.
    let rest = SearchCriteria {
        before: Some(21),
        ..criteria.clone()
    };
    let (new, old) = (item("report new", 20), item("report old", 10));
    let all = RemoteFolder {
        role: Some(MailboxRole::All),
        ..folder("all", "All Mail", None, 2)
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            all,
            folder("work", "Work", None, 1),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta(
            "all",
            None,
            delta(vec![new.clone(), old.clone()], "a", false, false),
        ),
        Action::Delta("work", None, delta(vec![new.clone()], "w", false, false)),
        Action::Hits("all", criteria.clone(), vec![new.clone()], vec![]),
        // Nothing new in a full page: the engine asks for a larger one.
        Action::Hits("all", rest.clone(), vec![new.clone()], vec![]),
        Action::Hits("all", rest, vec![new, old], vec![]),
    ]);
    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let all = remote_mailbox(&fx, account, "all");
    let work = remote_mailbox(&fx, account, "work");
    let labelled = remote_message(&fx, work, "report new").unwrap();
    assert!(remote_message(&fx, all, "report new").unwrap() < labelled);
    let page = |cursor| {
        let Response::Search(result) = engine
            .query(Query::Search(fluxmail_proto::Search {
                scope: fluxmail_proto::SearchScope::Account(account),
                criteria: criteria.clone(),
                remote: true,
                limit: 1,
                cursor,
            }))
            .unwrap()
        else {
            panic!("not a search answer")
        };
        let ids: Vec<MessageId> = result.messages.iter().map(|message| message.id).collect();
        (ids, result.next)
    };

    let (first, next) = page(None);
    assert_eq!(first, [labelled]);
    let (second, _) = page(Some(next.unwrap()));
    assert_eq!(second, [remote_message(&fx, all, "report old").unwrap()]);
    script.assert_done();
}

#[test]
fn a_newer_server_copy_cannot_hide_the_only_local_hit_or_the_hit_between_them() {
    let criteria = SearchCriteria {
        subject: Some("report".to_owned()),
        ..SearchCriteria::default()
    };
    let rest = SearchCriteria {
        before: Some(21),
        ..criteria.clone()
    };
    let all = RemoteFolder {
        role: Some(MailboxRole::All),
        ..folder("all", "All Mail", None, 2)
    };
    let new = item("report", 30);
    let middle = item("report from server", 20);
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            all,
            folder("work", "Work", None, 1),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta("all", None, delta(vec![new.clone()], "a", false, false)),
        Action::Delta(
            "work",
            None,
            delta(vec![item("report", 10)], "w", false, false),
        ),
        Action::Hits("all", criteria.clone(), vec![new.clone()], vec![]),
        Action::Hits("all", criteria.clone(), vec![new, middle.clone()], vec![]),
        Action::Hits("all", rest.clone(), vec![middle.clone()], vec![]),
        Action::Hits("all", rest, vec![middle], vec![]),
    ]);
    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let work = remote_mailbox(&fx, account, "work");
    let labelled = remote_message(&fx, work, "report").unwrap();
    let page = |remote, cursor| {
        let Response::Search(found) = engine
            .query(Query::Search(fluxmail_proto::Search {
                scope: fluxmail_proto::SearchScope::Account(account),
                criteria: criteria.clone(),
                remote,
                limit: 1,
                cursor,
            }))
            .unwrap()
        else {
            panic!("not a search answer")
        };
        found
    };
    assert_eq!(page(false, None).messages.first().unwrap().id, labelled);
    let first = page(true, None);
    assert_eq!(
        first.messages.first().unwrap().subject,
        "report from server"
    );
    let second = page(true, Some(first.next.unwrap()));
    assert_eq!(second.messages.first().unwrap().id, labelled);
    assert!(second.next.is_none());
    script.assert_done();
}

#[test]
fn a_server_search_keeps_a_hit_with_a_nonmatching_copy_above_the_cursor() {
    let criteria = SearchCriteria {
        text: Some("unindexed".to_owned()),
        ..SearchCriteria::default()
    };
    let rest = SearchCriteria {
        before: Some(21),
        ..criteria.clone()
    };
    let all = RemoteFolder {
        role: Some(MailboxRole::All),
        ..folder("all", "All Mail", None, 2)
    };
    let script = Script::new([
        Action::Folders(vec![
            folder("in", "Inbox", None, 0),
            all,
            folder("work", "Work", None, 1),
        ]),
        Action::Delta("in", None, delta(vec![], "i", false, false)),
        Action::Delta(
            "all",
            None,
            delta(vec![item("new", 20), item("old", 10)], "a", false, false),
        ),
        Action::Delta(
            "work",
            None,
            delta(vec![item("old", 30)], "w", false, false),
        ),
        Action::Hits("all", criteria.clone(), vec![item("new", 20)], vec![]),
        Action::Hits("all", rest, vec![item("old", 10)], vec![]),
    ]);
    let (fx, engine, _events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let all = remote_mailbox(&fx, account, "all");
    let page = |cursor| {
        let Response::Search(found) = engine
            .query(Query::Search(fluxmail_proto::Search {
                scope: fluxmail_proto::SearchScope::Account(account),
                criteria: criteria.clone(),
                remote: true,
                limit: 1,
                cursor,
            }))
            .unwrap()
        else {
            panic!("not a search answer")
        };
        found
    };
    let first = page(None);
    assert_eq!(
        first.messages.first().unwrap().id,
        remote_message(&fx, all, "new").unwrap()
    );
    let second = page(Some(first.next.unwrap()));
    assert_eq!(
        second.messages.first().unwrap().id,
        remote_message(&fx, all, "old").unwrap()
    );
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
        calendars: Vec::new(),
        security: None,
        receipt_to: None,
        unsubscribe: None,
        report: None,
        invitation: None,
        protected_headers: None,
        verification_code: None,
        safe_html: None,
        blocked_remote: 0,
        loadable_remote: 0,
        unloadable_remote: 0,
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

    let (fx, engine, events, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let message = remote_message(&fx, remote_mailbox(&fx, account, "INBOX"), "big-mail").unwrap();
    let writes = || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| {
                event.attachment_change() == Some(fluxmail_proto::AttachmentChange::Availability)
            })
            .count()
    };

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
    assert_eq!(writes(), 0);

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
    assert_eq!(writes(), 1);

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
    assert_eq!(writes(), 0);
    script.assert_done();
}

/// A body the server took apart itself, with a file, an embedded image and
/// the text around them.
fn structured_body() -> fluxmail_proto::MessageBody {
    let file = |part: &str, name: &str, mime_type: &str, inline: bool| fluxmail_proto::Attachment {
        part: PartId(part.to_owned()),
        name: Some(name.to_owned()),
        mime_type: mime_type.to_owned(),
        size: 4,
        content_id: inline.then(|| "logo".to_owned()),
        inline,
        location: fluxmail_proto::AttachmentLocation::Remote,
    };
    fluxmail_proto::MessageBody {
        text: Some("See attached PDF.".to_owned()),
        attachments: vec![
            file("blob-logo", "logo.png", "image/png", true),
            file("blob-pdf", "report.pdf", "application/pdf", false),
        ],
        ..crate::parse::body(MessageId::new(0), b"Subject: big\r\n\r\n")
    }
}

#[test]
fn a_heavy_message_is_listed_when_opened_even_while_it_is_snoozed() {
    let rig = Rig::new(Placement::Direct);
    let big = RemoteItem {
        size: 2 * 1024 * 1024,
        has_attachments: Some(true),
        ..item("big", 10)
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![big], "i", false, false)),
        Action::Body("big", Box::new(structured_body())),
    ]);
    rig.run(&script, &FULL).unwrap();
    let id = rig.message(rig.mailbox("in").mailbox.id, "big");
    let (location, generation) = {
        let mut storage = rig.shared.lock().unwrap();
        storage.set_snoozed(&[id], Some(100)).unwrap();
        (
            storage.message_location(id).unwrap().unwrap(),
            storage.attachment_generation(id).unwrap(),
        )
    };
    let events = rig.shared.subscribe();
    rig.driver(&script)
        .serve(&rig.ctx(), &Request::Body { id, location })
        .unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::AttachmentIndexChanged))
    );
    let mut storage = rig.shared.lock().unwrap();
    assert_eq!(storage.message_body(id).unwrap(), None);
    let filter = fluxmail_proto::AttachmentFilter::default();
    assert_eq!(storage.attachment_results(&filter, 0, 5).unwrap().total, 0);
    storage.set_snoozed(&[id], None).unwrap();
    assert!(
        storage
            .attachment_pending(None, None, 5)
            .unwrap()
            .is_empty()
    );
    let results = storage.attachment_results(&filter, 0, 5).unwrap();
    let [found] = results.groups.as_slice() else {
        panic!("{results:?}");
    };
    assert_eq!(Some(found.generation), generation);
    let [listed] = found.group.attachments.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(listed.part.0, "blob-pdf");
    script.assert_done();
}

#[test]
fn undescribed_messages_are_downloaded_for_their_files_only_when_asked() {
    let ids = ["f", "e", "d", "c", "b", "a"];
    let items = ids.into_iter().zip((10..16).rev()).map(|(id, date)| {
        let metadata = item(id, date);
        RemoteItem {
            has_attachments: None,
            ..metadata
        }
    });
    let broken = |id| Action::RawFailure(id, RemoteError::new(RemoteErrorKind::Protocol, "broken"));
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 6)]),
        Action::Delta("in", None, delta(items.collect(), "i", false, false)),
        // The first page: one broken message does not end it.
        Action::Raw("f", RAW.to_vec()),
        broken("e"),
        Action::Raw("d", RAW.to_vec()),
        Action::Raw("c", RAW.to_vec()),
        // The second: the server answers for the account.
        Action::RawFailure("b", RemoteError::new(RemoteErrorKind::Denied, "no")),
        // Asked again: two broken ones in a row.
        broken("e"),
        broken("b"),
    ]);
    let (_fx, engine, _, account) = started(
        ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        &script,
    );
    let scan = |before, download| {
        let response = engine
            .query(Query::RefreshAttachmentIndex {
                account: Some(account),
                before,
                limit: 100,
                cached_only: Vec::new(),
                download,
            })
            .unwrap();
        let Response::RefreshAttachmentIndex(page) = response else {
            panic!("{response:?}")
        };
        (page.listed, page.unavailable, page.next, page.cached_only)
    };
    assert_eq!(scan(None, false), (0, 6, None, vec![account]));

    let (listed, unavailable, next, cached_only) = scan(None, true);
    assert_eq!((listed, unavailable, cached_only), (3, 1, vec![]));
    assert!(next.is_some());
    assert_eq!(scan(next, true), (0, 2, None, vec![account]));
    let response = engine
        .query(Query::AttachmentResults {
            filter: Default::default(),
            offset: 0,
            limit: 20,
        })
        .unwrap();
    let Response::AttachmentResults(results) = response else {
        panic!("{response:?}")
    };
    assert_eq!((results.total, results.incomplete), (3, 0));

    assert_eq!(scan(None, true), (0, 3, None, vec![account]));
    script.assert_done();
}

#[test]
fn retention_download_returns_the_blob_without_populating_the_part_cache() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 10)], "i", false, false)),
        Action::Part("a", "blob-pdf", b"%PDF".to_vec()),
    ]);
    rig.run(&script, &FULL).unwrap();
    let id = rig.message(rig.mailbox("in").mailbox.id, "a");
    let part = PartId("blob-pdf".into());
    let request = Request::Part {
        id,
        location: rig.fixture.storage.message_location(id).unwrap().unwrap(),
        part: part.clone(),
        cache: false,
    };
    let bytes = rig
        .driver(&script)
        .serve(&rig.ctx(), &request)
        .unwrap()
        .part()
        .unwrap();
    assert_eq!(bytes, b"%PDF");
    assert!(!rig.fixture.storage.part_cached(id, &part).unwrap());
    script.assert_done();
}

#[test]
fn range_fallback_announces_the_whole_part_it_cached() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 10)], "i", false, false)),
        Action::Part("a", "blob-pdf", b"%PDF".to_vec()),
    ]);
    rig.run(&script, &FULL).unwrap();
    let id = rig.message(rig.mailbox("in").mailbox.id, "a");
    let location = rig.fixture.storage.message_location(id).unwrap().unwrap();
    let part = PartId("blob-pdf".into());
    let request = Request::PartRange {
        id,
        location,
        part: part.clone(),
        offset: 1,
        length: 2,
    };
    let events = rig.shared.subscribe();
    let bytes = rig
        .driver(&script)
        .serve(&rig.ctx(), &request)
        .unwrap()
        .range(1, 2)
        .unwrap();
    assert_eq!(bytes, b"PD");
    assert_eq!(
        rig.fixture
            .storage
            .message_part(id, &part)
            .unwrap()
            .as_deref(),
        Some(b"%PDF".as_slice())
    );
    assert!(matches!(
        events.try_recv(),
        Ok(Event::AttachmentChanged {
            change: fluxmail_proto::AttachmentChange::Availability
        })
    ));
    script.assert_done();
}

#[test]
fn a_store_download_overtaken_by_another_source_is_returned_but_not_kept() {
    let rig = Rig::new(Placement::Direct);
    let listing = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 10)], "i", false, false)),
    ]);
    rig.run(&listing, &FULL).unwrap();
    let id = rig.message(rig.mailbox("in").mailbox.id, "a");
    let location = rig
        .shared
        .lock()
        .unwrap()
        .message_location(id)
        .unwrap()
        .unwrap();
    let mut storage = rig.fixture.storage.clone();
    let script = Script::new([
        Action::DuringPart(Box::new(move || {
            for raw in [b"Subject: a\r\n\r\none", b"Subject: a\r\n\r\ntwo"] {
                storage
                    .set_message_body(id, raw.to_vec(), String::new())
                    .unwrap();
            }
        })),
        Action::Part("a", "blob-pdf", b"%PDF".to_vec()),
    ]);
    let part = PartId("blob-pdf".to_owned());
    let request = Request::Part {
        id,
        location,
        part: part.clone(),
        cache: true,
    };
    let bytes = rig
        .driver(&script)
        .serve(&rig.ctx(), &request)
        .unwrap()
        .part()
        .unwrap();
    assert_eq!(bytes, b"%PDF");
    assert!(!rig.fixture.storage.part_cached(id, &part).unwrap());
    script.assert_done();
}

#[test]
fn flags_the_server_puts_off_are_announced_for_a_retry_until_they_are_sent() {
    use fluxmail_proto::FlagChange;
    let both = MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    };
    let script = Script::new([
        Action::Folders(vec![folder("in", "Inbox", None, 1)]),
        Action::Delta("in", None, delta(vec![item("a", 10)], "i", false, false)),
        Action::FlagsFailure(put_off()),
        Action::Flags(vec![RemoteEdit {
            id: "a".to_owned(),
            flags: both,
            edits: FlagEdits {
                flags: both,
                ..FlagEdits::default()
            },
        }]),
    ]);
    let (fx, engine, events, account) =
        started(ServerSettings::Graph(GraphSettings::default()), &script);
    let inbox = remote_mailbox(&fx, account, "in");
    let message = remote_message(&fx, inbox, "a").unwrap();
    let change = |change: FlagChange| {
        engine
            .execute(Command::SetFlags {
                messages: vec![message],
                change,
            })
            .unwrap();
        loop {
            if let Event::SyncStateChanged(sync) = events.recv_blocking().unwrap() {
                break (sync.state, sync.retry_at);
            }
        }
    };

    let (state, retry_at) = change(FlagChange {
        flagged: Some(true),
        ..FlagChange::default()
    });
    assert!(matches!(state, SyncState::Failed(_)), "{state:?}");
    assert!(retry_at.is_some());

    // A push that is no full round clears the failure as well.
    let sent = change(FlagChange {
        seen: Some(true),
        ..FlagChange::default()
    });
    assert_eq!(sent, (SyncState::Idle, None));
    script.assert_done();
}

/// The folders "in" and "work" with these unread counts, as listed.
fn two_counted(total: u32, inbox: u32, work: u32) -> Action {
    let counted = |id, name, unread| RemoteFolder {
        unread,
        ..folder(id, name, None, total)
    };
    Action::Folders(vec![
        counted("in", "Inbox", inbox),
        counted("work", "Work", work),
    ])
}

/// The unread counts stored for "in" and "work".
fn two_counts(rig: &Rig) -> (u32, u32) {
    (
        rig.mailbox("in").mailbox.unread,
        rig.mailbox("work").mailbox.unread,
    )
}

fn unchanged(remote: &'static str) -> Action {
    Action::Delta(remote, Some("s"), delta(Vec::new(), "s", false, false))
}

#[test]
fn unread_counts_listed_while_a_read_change_is_put_off_include_it_in_every_label() {
    // A message of both folders is marked read, or unread, in one of them.
    for (seen, before, after) in [(true, 2, 1), (false, 1, 2)] {
        let rig = Rig::new(Placement::Direct);
        let mut both = item("a", 10);
        both.flags.seen = !seen;
        let changed = MessageFlags {
            seen,
            ..MessageFlags::default()
        };
        let edited = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        let script = Script::new([
            two_counted(3, before, before),
            Action::Delta("in", None, delta(vec![both.clone()], "s", false, false)),
            Action::Delta("work", None, delta(vec![both], "s", false, false)),
            Action::FlagsFailure(put_off()),
            two_counted(3, before, before),
            unchanged("in"),
            unchanged("work"),
            Action::Flags(vec![RemoteEdit {
                id: "a".to_owned(),
                flags: changed,
                edits: FlagEdits {
                    flags: edited,
                    ..FlagEdits::default()
                },
            }]),
            two_counted(3, after, after),
            unchanged("in"),
            unchanged("work"),
        ]);
        rig.run(&script, &FULL).unwrap();
        assert_eq!(two_counts(&rig), (before, before));
        let message = rig.message(rig.mailbox("in").mailbox.id, "a");
        rig.shared
            .lock()
            .unwrap()
            .set_flags(&[(message, changed)], true)
            .unwrap();

        rig.run(&script, &FULL).unwrap();
        assert_eq!(two_counts(&rig), (after, after), "put off, seen: {seen}");

        // The server's counts have it now.
        rig.run(&script, &FULL).unwrap();
        assert_eq!(two_counts(&rig), (after, after), "sent, seen: {seen}");
        script.assert_done();
    }
}

#[test]
fn a_read_change_marked_in_two_labels_counts_once_in_each() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        two_counted(3, 3, 3),
        Action::Delta("in", None, delta(vec![item("a", 10)], "s", false, false)),
        Action::Delta("work", None, delta(vec![item("a", 10)], "s", false, false)),
        // Both, then each on its own.
        Action::FlagsFailure(put_off()),
        Action::FlagsFailure(put_off()),
        Action::FlagsFailure(put_off()),
        two_counted(3, 3, 3),
        unchanged("in"),
        unchanged("work"),
    ]);
    rig.run(&script, &FULL).unwrap();
    for remote in ["in", "work"] {
        read_here(&rig, rig.message(rig.mailbox(remote).mailbox.id, "a"));
    }
    rig.run(&script, &FULL).unwrap();
    assert_eq!(two_counts(&rig), (2, 2));
    script.assert_done();
}

#[test]
fn a_refused_read_change_leaves_every_unread_count_and_one_still_put_off_stays_in() {
    let rig = Rig::new(Placement::Direct);
    let script = Script::new([
        two_counted(3, 3, 3),
        Action::Delta(
            "in",
            None,
            delta(vec![item("a", 10), item("b", 11)], "s", false, false),
        ),
        Action::Delta("work", None, delta(vec![item("a", 10)], "s", false, false)),
        // Both, then each on its own.
        Action::FlagsFailure(put_off()),
        Action::FlagsFailure(put_off()),
        Action::FlagsFailure(put_off()),
        two_counted(3, 3, 3),
        unchanged("in"),
        unchanged("work"),
        // Both, then "a" on its own, then "b".
        Action::FlagsFailure(refusal()),
        Action::FlagsFailure(refusal()),
        Action::Item("in", "a", Ok(Some(item("a", 10)))),
        Action::FlagsFailure(put_off()),
        two_counted(3, 3, 3),
    ]);
    rig.run(&script, &FULL).unwrap();
    let inbox = rig.mailbox("in").mailbox.id;
    read_here(&rig, rig.message(inbox, "a"));
    read_here(&rig, rig.message(inbox, "b"));
    rig.run(&script, &FULL).unwrap();
    assert_eq!(two_counts(&rig), (1, 2));

    assert!(
        matches!(rig.run(&script, &Scope::Only(vec![])), Err(Error::Remote(error)) if error.is_refusal())
    );
    assert_eq!(two_counts(&rig), (2, 3));
    script.assert_done();
}
