//! The mail list's header and empty states over the real engine, with sync
//! states told and page reads held back as a slow server would.

mod records;
mod server;
mod team;

use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    GmailSettings, MailView, MailboxRole, MessageFlags, MessageScope, MessageSummary, NewAccount,
    RemoteSearch, SavedSearchId, Search, SearchCriteria, SearchScope, ServerSettings, ThreadId,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::platform::{Idiom, Os};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};
use serde_json::json;
use tempfile::tempdir;

use super::*;
use crate::backend::{Backend, open_ephemeral};

const ACCOUNT: AccountId = AccountId::new(1);
const OTHER: AccountId = AccountId::new(2);
const MESSAGE: MessageId = MessageId::new(1);
const SUBJECT: &str = "Dome schedule";
/// The newer message a server tells of while others keep changing.
const ARRIVAL: &str = "Comet sighted";
const SHOW_ALL: &str = "id:pane-mailbox >> role:button[Show all messages]";
const GONE: Duration = Duration::from_secs(5);
/// Longer than an answer of the engine takes to arrive.
const SETTLED: Duration = Duration::from_millis(300);
/// Longer than a burst of changes lasts, so each change stands alone.
const APART: Duration = Duration::from_millis(150);
/// Longer than the changes are apart.
const SLOW_READ: Duration = Duration::from_millis(400);

/// Page reads that wait. Only one test holds them.
static HELD: AtomicU32 = AtomicU32::new(0);
/// The page reads a burst of changes caused. Only one test counts them.
static COUNTED: AtomicU32 = AtomicU32::new(u32::MAX);
/// The page reads that changes during a held one caused, itself included.
/// Only one test counts them.
static RELOADS: AtomicU32 = AtomicU32::new(u32::MAX);

thread_local! {
    /// In the scripted two-account fixture, only a requested worker finishes.
    static SYNC_FIXTURE: Cell<Option<Store>> = const { Cell::new(None) };
    static GATE: RefCell<Option<(Sender<()>, Receiver<()>)>> = const { RefCell::new(None) };
    static READS: Cell<u32> = const { Cell::new(0) };
    /// Whether [`ARRIVAL`] is there and pages are read slowly.
    static ARRIVED: Cell<bool> = const { Cell::new(false) };
    /// A saved search restored with server lookup enabled. The local engine
    /// supplies its real matches and the scripted server supplies the status.
    static SEARCH_ONLINE: Cell<bool> = const { Cell::new(false) };
    /// The next read of a message's record fails.
    static FAIL_RECORD: Cell<bool> = const { Cell::new(false) };
}

struct HoldingBackend(SharedBackend);

impl Backend for HoldingBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        if let Some(answer) = server::groups::default_target(&query) {
            return Box::pin(async move { Ok(answer) });
        }
        if let Some(answer) = team::reading::response(&query) {
            return Box::pin(async move { Ok(answer) });
        }
        if let Some(answer) = team::calendar::response(&query) {
            return answer;
        }
        if let Query::Organizer(request) = &query {
            team::before_page(request);
            if ARRIVED.get() {
                let answer = self.0.request(query);
                return Box::pin(async move {
                    timer(SLOW_READ).await;
                    answer.await
                });
            }
        }
        if matches!(&query, Query::MessageRecord(_)) && FAIL_RECORD.replace(false) {
            return Box::pin(async { Err(Failure::new(FailureKind::Unavailable, "not ready")) });
        }
        if matches!(&query, Query::ValidateAttachments { files } if files.len() == 2) {
            team::attachments::before_commit();
        }
        if let Query::Search(search) = &query
            && !search.remote
            && server::groups::probe(search)
        {
            return Box::pin(async { Err(Failure::new(FailureKind::Unavailable, "offline")) });
        }
        let remote = match &query {
            Query::SearchChecked {
                search,
                address,
                settings,
            } => Some((search, Some((address, settings)))),
            Query::Search(search) if search.remote => Some((search, None)),
            _ => None,
        };
        if let Some((search, target)) = remote {
            let recording = server::record(search, target);
            let checked = target.is_some();
            let later = search.cursor.is_some();
            let local = self.0.request(Query::Search(Search {
                remote: false,
                cursor: if recording {
                    None
                } else {
                    search.cursor.clone()
                },
                ..search.clone()
            }));
            let online = SEARCH_ONLINE.get();
            return Box::pin(async move {
                let response = local.await?;
                if let Response::Search(mut page) = response {
                    page.remote = if server::conflict() {
                        RemoteSearch::Failed(Failure::new(FailureKind::Conflict, "stale target"))
                    } else if server::no_folder() {
                        RemoteSearch::NotRequested
                    } else if online {
                        if recording {
                            server::publish(&mut page, later);
                        }
                        RemoteSearch::Complete
                    } else {
                        RemoteSearch::Failed(Failure::new(FailureKind::Unavailable, "offline"))
                    };
                    return Ok(if checked {
                        Response::SearchChecked(page)
                    } else {
                        Response::Search(page)
                    });
                }
                Ok(response)
            });
        }
        // The sidebar counts what is set aside with a page read of its own.
        let listed = matches!(
            &query,
            Query::Messages { scope, .. } if *scope != MessageScope::View(MailView::SetAside)
        );
        let gate = if listed {
            READS.set(READS.get() + 1);
            GATE.with_borrow(|gate| gate.as_ref().map(|(_, closed)| closed.clone()))
        } else {
            None
        };
        let answer = self.0.request(query);
        if listed && ARRIVED.get() {
            return Box::pin(async move {
                timer(SLOW_READ).await;
                let mut answer = answer.await?;
                if let Response::Messages(rows) = &mut answer
                    && let Some(older) = rows.first().cloned()
                {
                    let newer = MessageSummary {
                        id: MessageId::new(2),
                        thread: ThreadId::new(2),
                        subject: ARRIVAL.to_owned(),
                        date: older.date + 1,
                        ..older
                    };
                    rows.insert(0, newer);
                }
                Ok(answer)
            });
        }
        let Some(gate) = gate else {
            return answer;
        };
        HELD.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            while gate.recv().await.is_ok() {}
            answer.await
        })
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if team::calendar::reply(&command) {
            return Box::pin(async { Ok(()) });
        }
        if let Some(store) = SYNC_FIXTURE.get()
            && let Command::Sync { account } = &command
        {
            let account = *account;
            return Box::pin(async move {
                for id in [ACCOUNT, OTHER] {
                    if account.is_none_or(|target| target == id) {
                        store.apply(Event::SyncStateChanged(AccountSync {
                            account: id,
                            state: SyncState::Idle,
                            retry_at: None,
                        }));
                    }
                }
                Ok(())
            });
        }
        self.0.send(command)
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.0.subscribe()
    }
}

fn open_holding() -> BoxFuture<Result<SharedBackend, Failure>> {
    let engine = open_ephemeral();
    Box::pin(async move { Ok(Rc::new(HoldingBackend(engine.await?)) as SharedBackend) })
}

#[component]
fn ListApp() -> impl IntoElement {
    let shell = crate::app_shell(open_holding, None, None);
    let store = use_context::<Store>().unwrap();
    let nav = use_context::<crate::nav::Nav>().unwrap();
    server::fixture(store);
    team::fixture(store);
    on_host_event("open-account", move |id| {
        nav.open_account_settings(serde_json::from_value(id.clone()).unwrap());
    });
    on_host_event("remove-other", move |_| {
        store.apply(Event::AccountRemoved { id: OTHER });
    });
    on_host_event("two-accounts", move |scenario| {
        SYNC_FIXTURE.set(Some(store));
        let first_sync = scenario.as_str() == Some("first-sync");
        let second = if first_sync || scenario.as_bool() == Some(true) {
            "Ada"
        } else {
            "Ben"
        };
        for (id, name, address) in [
            (ACCOUNT, "Ada", "ada@example.org"),
            (OTHER, second, "ben@example.org"),
        ] {
            store.apply(Event::AccountUpdated(Account {
                id,
                display_name: name.to_owned(),
                address: EmailAddress::parse(address).unwrap(),
                settings: Some(ServerSettings::Gmail(GmailSettings::default())),
                sync_interval_secs: None,
            }));
            store.apply(Event::SyncStateChanged(AccountSync {
                account: id,
                state: if first_sync && id == ACCOUNT {
                    SyncState::Syncing
                } else {
                    SyncState::Idle
                },
                retry_at: None,
            }));
        }
    });
    on_host_event("worker", move |event| {
        store.apply(Event::SyncStateChanged(
            serde_json::from_value(event.clone()).unwrap(),
        ));
    });
    on_host_event("saved-search", move |event| {
        let id = SavedSearchId::new(1);
        store.apply(Event::SavedSearchesChanged(vec![SavedSearch {
            id,
            name: "Saved sky".to_owned(),
            search: serde_json::from_value(event.clone()).unwrap(),
        }]));
        nav.select_mailbox(crate::nav::Mailbox::SmartFolder(id));
    });
    on_host_event("fail-record", |_| FAIL_RECORD.set(true));
    on_host_event("search-online", |event| {
        SEARCH_ONLINE.set(event.as_bool().unwrap());
    });
    on_host_event("indexed", move |_| {
        store.apply(Event::MessagesUpserted(Vec::new()));
    });
    on_host_event("sync", move |state| {
        store.apply(Event::SyncStateChanged(AccountSync {
            account: ACCOUNT,
            state: serde_json::from_value(state.clone()).unwrap(),
            retry_at: None,
        }));
    });
    on_host_event("reload-slowly", move |_| {
        GATE.replace(Some(async_channel::unbounded()));
        store.apply(Event::MessagesUpserted(Vec::new()));
    });
    on_host_event("release", |_| drop(GATE.take()));
    // The message leaves while the list reads a page that still has it. That
    // answer arrives next, and the one to the reading after it never does.
    on_host_event("leave-while-reading", move |_| {
        GATE.replace(Some(async_channel::unbounded()));
        let before = READS.get();
        store.apply(Event::MessagesUpserted(Vec::new()));
        spawn(async move {
            while READS.get() == before {
                timer(Duration::from_millis(5)).await;
            }
            store.apply(Event::MessagesRemoved { ids: vec![MESSAGE] });
            drop(GATE.replace(Some(async_channel::unbounded())));
        });
    });
    // A sync tells of its messages one after another. The count is taken
    // once the list has had time to read what the last one changed.
    on_host_event("upserts", move |count| {
        let count = count.as_u64().unwrap();
        spawn(async move {
            timer(Duration::from_secs(1)).await;
            READS.set(0);
            for _ in 0..count {
                store.apply(Event::MessagesUpserted(Vec::new()));
                timer(Duration::from_millis(5)).await;
            }
            timer(Duration::from_secs(1)).await;
            COUNTED.store(READS.get(), Ordering::SeqCst);
        });
    });
    // A long sync, still telling of changes when the test is over.
    on_host_event("arrive-amid-changes", move |_| {
        ARRIVED.set(true);
        spawn(async move {
            for _ in 0..200 {
                store.apply(Event::MessagesUpserted(Vec::new()));
                timer(APART).await;
            }
        });
    });
    on_host_event("change-while-reading", move |_| {
        spawn(async move {
            timer(Duration::from_secs(1)).await;
            GATE.replace(Some(async_channel::unbounded()));
            READS.set(0);
            for _ in 0..5 {
                store.apply(Event::MessagesUpserted(Vec::new()));
                timer(APART).await;
            }
            drop(GATE.take());
            timer(Duration::from_secs(1)).await;
            RELOADS.store(READS.get(), Ordering::SeqCst);
        });
    });
    shell
}

/// The desktop app on an inbox of one read message without a star.
fn start(data: &Path) -> Headless {
    let message = NewMessage {
        uid: 1,
        subject: SUBJECT.to_owned(),
        date: 1_700_000_000,
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        ..NewMessage::default()
    };
    let mut app = start_with(data, Some(message));
    app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))
        .unwrap();
    app
}

/// The desktop app on an inbox of `message` alone, or of nothing.
fn start_with(data: &Path, message: Option<NewMessage>) -> Headless {
    start_for(data, message, Idiom::Desktop)
}

fn start_for(data: &Path, message: Option<NewMessage>, idiom: Idiom) -> Headless {
    start_messages(data, message.into_iter().collect(), idiom)
}

fn start_messages(data: &Path, messages: Vec<NewMessage>, idiom: Idiom) -> Headless {
    let mut storage = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    // Without server settings no worker tells sync states of its own.
    let (account, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    assert_eq!(account.id, ACCOUNT);
    let inbox = storage
        .insert_mailbox(
            ACCOUNT,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    if !messages.is_empty() {
        let stored = storage.insert_messages(inbox, messages).unwrap();
        assert_eq!(stored.added.first().unwrap().id, MESSAGE);
    }
    drop(storage);

    reopen_list(data, idiom)
}

fn reopen_list(data: &Path, idiom: Idiom) -> Headless {
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<ListApp>()));
    config.data_dir = Some(data.to_owned());
    config.environment.idiom = idiom;
    if idiom == Idiom::Phone {
        config.viewport = Size::new(px(390.0), px(844.0));
        config.environment.os = Os::Android;
    } else {
        config.viewport = Size::new(px(1280.0), px(860.0));
        config.environment.os = Os::MacOs;
    }
    Headless::start(config).unwrap()
}

/// The count of page reads once the app has stored it in `reads`.
fn counted(app: &mut Headless, reads: &AtomicU32) -> u32 {
    // `wait_until` looks again only when something renders, and the count
    // does not.
    let counted = (0..100).any(|_| {
        app.wait(Duration::from_millis(50)).unwrap();
        reads.load(Ordering::SeqCst) != u32::MAX
    });
    assert!(counted, "the reads were not counted");
    reads.load(Ordering::SeqCst)
}

#[test]
fn the_list_header_says_how_the_sync_stands() {
    const SYNCING: &str = "id:pane-mailbox >> text:Syncing mail…";
    const INCOMPLETE: &str = "id:pane-mailbox >> text:Mail sync is incomplete";
    const SCOPE: &str = "id:pane-mailbox >> text:All accounts";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(SCOPE).unwrap();

    app.send_host_event("sync", json!(SyncState::Syncing))
        .unwrap();
    app.wait_for(SYNCING).unwrap();
    assert!(!app.screen().matches(SCOPE).unwrap());

    let failure = Failure::new(FailureKind::Unavailable, "the server is away");
    app.send_host_event("sync", json!(SyncState::Failed(failure)))
        .unwrap();
    app.wait_for(INCOMPLETE).unwrap();
    assert!(!app.screen().matches(SYNCING).unwrap());
    assert!(!app.shows("Just updated"));

    app.send_host_event("sync", json!(SyncState::Idle)).unwrap();
    app.wait_for(SCOPE).unwrap();
    assert!(!app.screen().matches(INCOMPLETE).unwrap());
}

#[test]
fn a_busy_account_does_not_hide_or_block_another_accounts_failed_sync() {
    const SCOPE: &str = "id:pane-mailbox >> text:Mail sync is incomplete";
    const EMPTY: &str = "id:pane-mailbox >> text:No messages";
    const RUNNING: &str = "id:pane-mailbox >> text:Syncing mail…";
    let dir = tempdir().unwrap();
    let mut app = start_with(dir.path(), None);
    app.wait_for(EMPTY).unwrap();
    app.send_host_event("two-accounts", json!(null)).unwrap();
    worker(&mut app, OTHER, SyncState::Syncing, None);
    app.wait_for(RUNNING).unwrap();
    worker(&mut app, ACCOUNT, failed(FailureKind::Unavailable), None);
    app.wait_for(SCOPE).unwrap();
    app.wait_for("id:mail-sync-problems >> role:button[Retry sync for ada@example.org]")
        .unwrap();
    assert!(!app.screen().matches(EMPTY).unwrap());
    assert!(!app.screen().matches(RUNNING).unwrap());
    app.press("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Sync mail]").unwrap();
    app.wait_for_gone("id:mail-sync-problems", GONE).unwrap();
    // A global request would have finished Ben's sync too.
    app.wait_for(RUNNING).unwrap();
    app.wait_for(EMPTY).unwrap();
}

fn worker(app: &mut Headless, account: AccountId, state: SyncState, retry_at: Option<i64>) {
    app.send_host_event(
        "worker",
        json!(AccountSync {
            account,
            state,
            retry_at
        }),
    )
    .unwrap();
}

fn failed(kind: FailureKind) -> SyncState {
    SyncState::Failed(Failure::new(kind, "could not reach this server"))
}

const EDIT_FIRST: &str = "role:button[Edit the name and color of ada@example.org]";
const EDIT_OTHER: &str = "role:button[Edit the name and color of ben@example.org]";
const ALL_ACCOUNTS: &str = "role:button[Show all accounts]";

fn phone_with_namesakes(data: &Path) -> Headless {
    let mut app = start_for(data, None, Idiom::Phone);
    app.wait_for("label:Search mail").unwrap();
    app.send_host_event("two-accounts", json!(true)).unwrap();
    app
}

#[test]
fn phone_recovery_opens_only_the_failed_account_and_can_show_every_account() {
    const OPEN: &str = "id:mail-sync-problems >> role:button[Open settings for ben@example.org]";
    let dir = tempdir().unwrap();
    let mut app = phone_with_namesakes(dir.path());
    worker(&mut app, OTHER, failed(FailureKind::Unauthenticated), None);
    app.wait_for(OPEN).unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(ALL_ACCOUNTS).unwrap();
    app.wait_for(EDIT_OTHER).unwrap();
    assert!(!app.screen().matches(EDIT_FIRST).unwrap());

    app.press(ALL_ACCOUNTS).unwrap();
    app.wait_for(EDIT_FIRST).unwrap();
    app.wait_for(EDIT_OTHER).unwrap();
    app.wait_for_gone(ALL_ACCOUNTS, GONE).unwrap();
}

#[test]
fn phone_account_focus_ends_on_removal_or_a_general_visit() {
    let dir = tempdir().unwrap();
    let mut app = phone_with_namesakes(dir.path());
    app.send_host_event("open-account", json!(OTHER)).unwrap();
    app.wait_for(ALL_ACCOUNTS).unwrap();
    app.back().unwrap();
    app.wait_for("role:button[Accounts]").unwrap();
    app.press("role:button[Accounts]").unwrap();
    app.wait_for(EDIT_FIRST).unwrap();
    app.wait_for(EDIT_OTHER).unwrap();
    assert!(!app.screen().matches(ALL_ACCOUNTS).unwrap());

    app.send_host_event("open-account", json!(OTHER)).unwrap();
    app.wait_for(ALL_ACCOUNTS).unwrap();
    app.wait_for_gone(EDIT_FIRST, GONE).unwrap();
    app.send_host_event("remove-other", json!(null)).unwrap();
    app.wait_for(EDIT_FIRST).unwrap();
    app.wait_for_gone(EDIT_OTHER, GONE).unwrap();
    assert!(!app.screen().matches(ALL_ACCOUNTS).unwrap());
}

#[test]
fn phone_account_switch_asks_before_discarding_a_profile_draft() {
    const NAME: &str = "label:Display name";
    const DRAFT: &str = "Ada Lovelace";
    let dir = tempdir().unwrap();
    let mut app = phone_with_namesakes(dir.path());
    app.send_host_event("open-account", json!(OTHER)).unwrap();
    app.wait_for(EDIT_OTHER).unwrap();
    app.press(EDIT_OTHER).unwrap();
    app.wait_for(NAME).unwrap();
    app.clear(NAME).unwrap();
    app.type_text(NAME, DRAFT).unwrap();
    app.send_host_event("open-account", json!(OTHER)).unwrap();
    assert!(app.screen().dialogs().is_empty());
    assert_eq!(app.screen().input_text(NAME).unwrap(), Some(DRAFT));

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.send_host_event("open-account", json!(ACCOUNT)).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(app.screen().input_text(NAME).unwrap(), Some(DRAFT));

    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.send_host_event("open-account", json!(ACCOUNT)).unwrap();
    app.wait_for(EDIT_FIRST).unwrap();
    app.wait_for_gone(NAME, GONE).unwrap();
    assert!(!app.screen().matches(EDIT_OTHER).unwrap());
    assert_eq!(app.screen().dialogs().len(), 2);
}

#[test]
fn retry_skips_paused_and_signed_out_accounts_and_keeps_the_retry_time() {
    const SYNC: &str = "role:button[Sync mail]";
    const MENU: &str = "id:mail-sync-problems >> role:button[Review accounts]";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("two-accounts", json!(null)).unwrap();
    worker(
        &mut app,
        ACCOUNT,
        failed(FailureKind::Unauthenticated),
        None,
    );
    worker(
        &mut app,
        OTHER,
        failed(FailureKind::RateLimited),
        Some(2_100_000_000),
    );
    app.wait_for(MENU).unwrap();
    assert!(!app.screen().enabled(SYNC).unwrap());
    assert!(app.shows("Mail sync is incomplete"));
    worker(&mut app, ACCOUNT, failed(FailureKind::Unavailable), None);
    app.wait_until("may retry Ada alone", GONE, |s| s.enabled(SYNC) == Ok(true))
        .unwrap();
    app.press(MENU).unwrap();
    let retry = "role:menuitem[Retry sync for ada@example.org]";
    app.wait_for(retry).unwrap();
    assert!(!app.shows("Retry sync for ben@example.org"));
    app.press(retry).unwrap();
    app.wait_for("id:mail-sync-problems >> text:/Paused until .*ben@example.org/")
        .unwrap();
    app.wait_for("Mail sync is incomplete").unwrap();
    assert!(!app.shows("Mail sync is paused"));
    assert!(!app.screen().matches(MENU).unwrap());
    // Without a retry time the line says why it is paused.
    worker(&mut app, OTHER, failed(FailureKind::RateLimited), None);
    app.wait_for("id:mail-sync-problems >> text:/rate limit · ben@example.org/")
        .unwrap();
    worker(
        &mut app,
        ACCOUNT,
        failed(FailureKind::Unauthenticated),
        None,
    );
    worker(&mut app, OTHER, SyncState::Idle, None);
    app.wait_for("id:mail-sync-problems >> role:button[Open settings for ada@example.org]")
        .unwrap();
    app.press(SYNC).unwrap();
    app.wait(SETTLED).unwrap();
    assert!(app.shows("Sign in again to sync ada@example.org"));
}

#[test]
fn a_filtered_search_does_not_warn_about_an_unrelated_accounts_sync() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("two-accounts", json!(null)).unwrap();
    worker(&mut app, OTHER, failed(FailureKind::Unavailable), None);
    app.wait_for("id:mail-sync-problems").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Advanced search]").unwrap();
    app.wait_for("role:button[Run search]").unwrap();
    app.type_text("label:Subject", "Dome").unwrap();
    app.press("role:button[Account]").unwrap();
    app.press("role:menuitemradio[Ada]").unwrap();
    app.press("role:button[Run search]").unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for_gone("id:mail-sync-problems", GONE).unwrap();
    app.press("role:button[Sync mail]").unwrap();
    app.wait(SETTLED).unwrap();
    app.press("role:button[Clear search]").unwrap();
    app.wait_for("id:mail-sync-problems >> role:button[Retry sync for ben@example.org]")
        .unwrap();
}

fn saved_sky(app: &mut Headless, scope: SearchScope, subject: &str, remote: bool) {
    app.send_host_event(
        "saved-search",
        json!(Search {
            scope,
            criteria: SearchCriteria {
                subject: Some(subject.to_owned()),
                ..Default::default()
            },
            remote,
            limit: 50,
            cursor: None,
        }),
    )
    .unwrap();
}

const FIRST_SYNC: &str = "text:/More matches may appear as the first sync finishes/";

#[test]
fn advanced_search_waits_only_for_first_syncs_in_its_scope() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("two-accounts", json!("first-sync"))
        .unwrap();
    app.type_text("label:Search mail", "Elsewhere").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("On this device · all accounts").unwrap();
    app.wait_for(FIRST_SYNC).unwrap();
    app.wait_for("text:/Local copies in this scope: 1/")
        .unwrap();
    assert!(!app.shows("No matching messages"));
    let choose = |app: &mut Headless, address: &str| {
        app.press("role:button[Advanced search]").unwrap();
        app.wait_for("role:button[Run search]").unwrap();
        app.press("role:button[Account]").unwrap();
        app.press(&format!("role:menuitemradio[Ada · {address}]"))
            .unwrap();
        app.press("role:button[Run search]").unwrap();
        app.wait_for(&format!("On this device · {address}"))
            .unwrap();
    };
    choose(&mut app, "ben@example.org");
    app.wait_for("No matching messages").unwrap();
    app.wait_for("text:/Local copies in this scope: 0/")
        .unwrap();
    assert!(!app.screen().matches(FIRST_SYNC).unwrap());
    choose(&mut app, "ada@example.org");
    app.wait_for(FIRST_SYNC).unwrap();
    app.wait_for("text:/Local copies in this scope: 1/")
        .unwrap();
    assert!(!app.shows("No matching messages"));
    worker(&mut app, ACCOUNT, SyncState::Idle, None);
    app.wait_for("No matching messages").unwrap();
    app.wait_for_gone(FIRST_SYNC, GONE).unwrap();
    worker(&mut app, ACCOUNT, SyncState::Syncing, None);
    app.wait(SETTLED).unwrap();
    assert!(app.shows("No matching messages"));
    assert!(!app.screen().matches(FIRST_SYNC).unwrap());
}

#[test]
fn phone_smart_folders_keep_rows_and_explain_their_own_initial_sync() {
    let dir = tempdir().unwrap();
    let mut app = start_for(
        dir.path(),
        Some(NewMessage {
            uid: 1,
            subject: SUBJECT.to_owned(),
            ..Default::default()
        }),
        Idiom::Phone,
    );
    app.wait_for("label:Search mail").unwrap();
    app.send_host_event("two-accounts", json!("first-sync"))
        .unwrap();
    saved_sky(&mut app, SearchScope::Account(ACCOUNT), "Dome", false);
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("text:Dome schedule").unwrap();
    app.wait_for("id:search-limits").unwrap();
    app.wait_for(FIRST_SYNC).unwrap();
    saved_sky(&mut app, SearchScope::Account(OTHER), "Dome", false);
    app.wait_for("On this device · ben@example.org").unwrap();
    app.wait_for("No matching messages").unwrap();
    app.wait_for_gone(FIRST_SYNC, GONE).unwrap();
    app.wait_for_gone("text:Dome schedule", GONE).unwrap();
    saved_sky(&mut app, SearchScope::Account(ACCOUNT), "Other", false);
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for(FIRST_SYNC).unwrap();
    assert!(!app.shows("No matching messages"));
    worker(&mut app, ACCOUNT, failed(FailureKind::Unavailable), None);
    app.wait_for("id:mail-sync-problems >> role:button[Retry sync for ada@example.org]")
        .unwrap();
    app.wait_for_gone(FIRST_SYNC, GONE).unwrap();
}

#[test]
fn removing_the_account_in_advanced_search_requires_an_explicit_new_scope() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("two-accounts", json!(true)).unwrap();
    app.press("role:button[Advanced search]").unwrap();
    let run = "role:button[Run search]";
    app.wait_for(run).unwrap();
    app.type_text("label:Subject", "Dome").unwrap();
    app.press("role:button[Account]").unwrap();
    app.press("role:menuitemradio[Ada · ben@example.org]")
        .unwrap();
    app.wait_for("text:/Local copies in this scope: 0/")
        .unwrap();
    app.send_host_event("remove-other", json!(null)).unwrap();
    app.wait_for("Choose an available account or folder for this search.")
        .unwrap();
    assert!(!app.screen().enabled(run).unwrap());
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Dome")
    );
    app.press("role:button[Account]").unwrap();
    app.press("role:menuitemradio[Ada]").unwrap();
    app.wait_for("text:/Local copies in this scope: 1/")
        .unwrap();
    app.press(run).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
}

#[test]
fn a_saved_search_keeps_local_matches_and_retries_an_incomplete_server_search() {
    const TRY: &str = "id:search-limits >> role:button[Try again]";
    const PARTIAL: &str = "Couldn’t search every server. Some matches may be missing.";
    const EMPTY: &str = "No matches in the available mail";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("two-accounts", json!(null)).unwrap();
    saved_sky(&mut app, SearchScope::Account(ACCOUNT), "Dome", true);
    app.wait_for("Device and servers · ada@example.org")
        .unwrap();
    app.wait_for(PARTIAL).unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    saved_sky(&mut app, SearchScope::All, "Elsewhere", true);
    app.wait_for("Device and servers · All accounts").unwrap();
    app.wait_for(EMPTY).unwrap();
    app.wait_for("text:/Bodies indexed: 0/").unwrap();
    assert!(!app.shows("No matching messages"));
    app.send_host_event("search-online", json!(true)).unwrap();
    app.press(TRY).unwrap();
    app.wait_for("No matching messages").unwrap();
    app.wait_for_gone("id:search-limits", GONE).unwrap();
    assert!(!app.shows(EMPTY));
    app.send_host_event("search-online", json!(false)).unwrap();
    saved_sky(&mut app, SearchScope::Account(ACCOUNT), "Dome", true);
    app.wait_for(PARTIAL).unwrap();
    saved_sky(&mut app, SearchScope::Account(ACCOUNT), "Dome", false);
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    app.wait_for_gone(TRY, GONE).unwrap();
    assert!(!app.shows(PARTIAL));
    app.press("role:tab[Inbox]").unwrap();
    app.wait_for("id:pane-mailbox >> text:All accounts")
        .unwrap();
    assert!(!app.shows(PARTIAL));
}

#[test]
fn an_empty_search_recounts_newly_indexed_bodies_without_changing_the_query() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.type_text("label:Search mail", "Elsewhere").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("No matching messages").unwrap();
    app.wait_for("text:/Bodies indexed: 0/").unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    db.set_message_text(
        MESSAGE,
        &fluxmail_engine::MessageText {
            text: "Sky chart".to_owned(),
            ..Default::default()
        },
    )
    .unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    app.wait_for("text:/Bodies indexed: 1/").unwrap();
    assert!(app.shows("No matching messages"));
    db.set_message_text(
        MESSAGE,
        &fluxmail_engine::MessageText {
            text: "Elsewhere under the dome".to_owned(),
            ..Default::default()
        },
    )
    .unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    app.wait_for_gone("No matching messages", GONE).unwrap();
    assert!(!app.screen().matches("id:search-limits").unwrap());
}

#[test]
fn a_burst_of_changes_reloads_the_list_at_most_twice() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    let mut reads = |count: u32| {
        COUNTED.store(u32::MAX, Ordering::SeqCst);
        app.send_host_event("upserts", json!(count)).unwrap();
        counted(&mut app, &COUNTED)
    };
    let one = reads(1);
    assert!(one > 0);
    let burst = reads(20);
    assert!(burst <= 2 * one, "{burst} reads, {one} for one change");
}

#[test]
fn new_mail_shows_while_changes_keep_coming_faster_than_the_list_reads() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("arrive-amid-changes", json!(null))
        .unwrap();
    app.wait_for_within(&format!("id:pane-mailbox >> text:{ARRIVAL}"), GONE)
        .unwrap();
}

#[test]
fn changes_during_a_reload_cause_one_more() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("change-while-reading", json!(null))
        .unwrap();
    assert_eq!(counted(&mut app, &RELOADS), 2);
}

#[test]
fn a_folder_known_to_be_empty_stays_so_during_later_syncs() {
    const EMPTY: &str = "id:pane-mailbox >> text:No messages";
    const FETCHING: &str = "id:pane-mailbox >> text:Checking the mail server…";
    const SYNCING: &str = "id:pane-mailbox >> text:Syncing mail…";
    let dir = tempdir().unwrap();
    let mut app = start_with(dir.path(), None);
    app.wait_for(EMPTY).unwrap();

    // Until a sync ends, nobody knows what the server holds.
    app.send_host_event("sync", json!(SyncState::Syncing))
        .unwrap();
    app.wait_for(FETCHING).unwrap();
    assert!(!app.screen().matches(EMPTY).unwrap());

    app.send_host_event("sync", json!(SyncState::Idle)).unwrap();
    app.wait_for(EMPTY).unwrap();
    app.wait_for_gone(SYNCING, GONE).unwrap();

    app.send_host_event("sync", json!(SyncState::Syncing))
        .unwrap();
    app.wait_for(SYNCING).unwrap();
    assert!(app.screen().matches(EMPTY).unwrap());
    assert!(!app.screen().matches(FETCHING).unwrap());
}

#[test]
fn a_message_that_left_does_not_return_with_an_older_answer() {
    let row = format!("id:pane-mailbox >> text:{SUBJECT}");
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.send_host_event("leave-while-reading", json!(null))
        .unwrap();
    app.wait_for_gone(&row, GONE).unwrap();
    // Nothing on screen tells that the answer arrived.
    app.wait(SETTLED).unwrap();
    assert!(!app.screen().matches(&row).unwrap());
}

#[test]
fn a_reload_keeps_the_button_of_an_empty_list() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.press("role:button[/^Starred/]").unwrap();
    app.wait_for(SHOW_ALL).unwrap();
    let button = app.screen().press_target(SHOW_ALL).unwrap();
    assert!(button.is_some());

    app.send_host_event("reload-slowly", json!(null)).unwrap();
    app.wait_until("the list reads its page again", GONE, |_| {
        HELD.load(Ordering::SeqCst) > 0
    })
    .unwrap();
    app.settle();
    assert_eq!(app.screen().press_target(SHOW_ALL).unwrap(), button);

    app.send_host_event("release", json!(null)).unwrap();
    // Nothing on screen tells that the answer arrived.
    assert!(app.wait_until("nothing", SETTLED, |_| false).is_err());
    assert_eq!(app.screen().press_target(SHOW_ALL).unwrap(), button);
    app.press(SHOW_ALL).unwrap();
    app.wait_for(&format!("id:pane-mailbox >> text:{SUBJECT}"))
        .unwrap();
}
