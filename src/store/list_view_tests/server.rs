//! The fake backend records exactly which search terms would be sent.
//! Account settings only reach the store. No workers or servers are created.

use std::sync::Mutex;

use fluxmail_proto::{
    Auth, Endpoint, GraphSettings, ImapSettings, JmapSettings, Pop3Retention, Pop3Settings,
    SearchCursor, SearchResult, Security,
};

use super::*;

const ADVANCED: &str = "role:button[Advanced search]";
const INCLUDE: &str = "role:switch[Also search this mail server]";
const LOCAL: &str = "role:button[Run search]";
const SERVER: &str = "role:button[Search device and server]";
const REPEAT: &str = "id:server-snapshot >> role:button[Search again]";
const TRY: &str = "id:search-limits >> role:button[Try again]";
const MORE: &str = "id:pane-mailbox >> role:button[Load more]";
const SUBJECT_FIELD: &str = "label:Subject";
const CHANGED: &str = "The account or server changed. Open advanced search to choose again.";

thread_local! {
    static PROBE: Cell<Option<Store>> = const { Cell::new(None) };
    static PHONE_PROBE: Cell<bool> = const { Cell::new(false) };
    static CONFLICT: Cell<Option<(&'static AtomicU32, bool)>> = const { Cell::new(None) };
    static TRACK_PAGES: Cell<bool> = const { Cell::new(false) };
    static LOCAL_RESULT: Cell<bool> = const { Cell::new(false) };
    static SWITCH_DURING_SEARCH: Cell<bool> = const { Cell::new(false) };
}

// Only server_search_requires_an_explicit_run_and_never_repeats_on_arrival
// installs the probe. Other fixtures cannot contribute to its request log.
static CALLS: Mutex<Vec<Search>> = Mutex::new(Vec::new());
static PHONE_CALLS: AtomicU32 = AtomicU32::new(0);
static CONFLICT_CALLS: AtomicU32 = AtomicU32::new(0);
static SAVED_CALLS: AtomicU32 = AtomicU32::new(0);
static SERVER_PAGES: Mutex<Vec<(bool, u32)>> = Mutex::new(Vec::new());

pub(super) fn record(search: &Search, target: Option<(&EmailAddress, &ServerSettings)>) -> bool {
    assert_eq!(
        target.is_some(),
        matches!(search.scope, SearchScope::Account(_))
    );
    assert!(search.remote);
    if let Some((address, settings)) = target
        && let Some(store) = SYNC_FIXTURE.get()
    {
        assert!(store.accounts().into_iter().any(|entry| {
            search.scope == SearchScope::Account(entry.id)
                && &entry.address == address
                && entry.settings.as_ref() == Some(settings)
        }));
    }
    if let Some((calls, _)) = CONFLICT.get() {
        calls.fetch_add(1, Ordering::SeqCst);
    }
    if TRACK_PAGES.get() {
        SERVER_PAGES
            .lock()
            .unwrap()
            .push((search.cursor.is_none(), search.limit));
    }
    if PHONE_PROBE.get() {
        assert_eq!(search.scope, SearchScope::Account(ACCOUNT));
        assert_eq!(search.criteria.subject.as_deref(), Some("Dome"));
        assert!(
            matches!(target, Some((address, ServerSettings::Graph(graph)))
            if address.as_str() == "ada@example.org" && graph.mailbox.as_ref()
                .is_some_and(|mailbox| mailbox.as_str() == "team@example.org"))
        );
        PHONE_CALLS.fetch_add(1, Ordering::SeqCst);
        return false;
    }
    if PROBE.get().is_none() {
        return false;
    }
    assert!(
        target.is_some_and(|(address, settings)| address.as_str() == "ada@example.org"
            && settings == &ServerSettings::Gmail(GmailSettings::default()))
    );
    CALLS.lock().unwrap().push(search.clone());
    true
}

pub(super) fn no_folder() -> bool {
    LOCAL_RESULT.get()
}

pub(super) fn conflict() -> bool {
    CONFLICT.get().is_some_and(|(_, changed)| changed)
}

pub(super) fn publish(page: &mut SearchResult, later: bool) {
    let store = PROBE.get().unwrap();
    let Some(row) = page.messages.first_mut() else {
        return;
    };
    if SWITCH_DURING_SEARCH.replace(false) {
        // Simulate changing providers after a request has left, before
        // receiving its headers and its page.
        provider(store, "graph");
        row.id = MessageId::new(702);
        row.subject = "Dome stale response".to_owned();
    } else if later {
        row.id = MessageId::new(700);
        row.subject = "Dome server history".to_owned();
        row.date -= 1_000_000;
    }
    // Both first and second pages are sparse with a subsequent cursor.
    page.next = Some(SearchCursor::after(row));
    store.apply(Event::MessagesUpserted(page.messages.clone()));
}

pub(super) fn fixture(store: Store) {
    on_host_event("search-probe", move |event| {
        if event.as_str() == Some("phone") {
            PHONE_PROBE.set(true);
        } else {
            PROBE.set(Some(store));
        }
        let mut folder = store
            .mailboxes()
            .into_iter()
            .find(|entry| entry.account == ACCOUNT)
            .unwrap();
        folder.id = MailboxId::new(701);
        folder.account = OTHER;
        store.apply(Event::MailboxesChanged {
            account: OTHER,
            mailboxes: vec![folder],
        });
    });
    on_host_event("search-local", |event| {
        LOCAL_RESULT.set(event.as_bool().unwrap())
    });
    on_host_event("search-conflict", |event| {
        CONFLICT.set(Some((&CONFLICT_CALLS, event.as_bool().unwrap())))
    });
    on_host_event("saved-conflict", |event| {
        CONFLICT.set(Some((&SAVED_CALLS, event.as_bool().unwrap())))
    });
    on_host_event("track-pages", |_| TRACK_PAGES.set(true));
    on_host_event("search-provider", move |event| {
        provider(store, event.as_str().unwrap());
    });
    on_host_event("change-during-search", |_| SWITCH_DURING_SEARCH.set(true));
    on_host_event("restore-search", move |_| {
        store.run_operation(async move {
            store
                .add_saved_search(
                    "Old server search".to_owned(),
                    Search {
                        scope: SearchScope::Account(ACCOUNT),
                        criteria: SearchCriteria {
                            subject: Some("Dome".to_owned()),
                            ..SearchCriteria::default()
                        },
                        remote: true,
                        limit: 50,
                        cursor: None,
                    },
                )
                .await
                .unwrap();
        });
    });
}

fn provider(store: Store, name: &str) {
    let mut account = store
        .accounts()
        .into_iter()
        .find(|entry| entry.id == ACCOUNT)
        .unwrap();
    let endpoint = |port| Endpoint {
        host: "mail.example.org".to_owned(),
        port,
        security: Security::Tls,
    };
    let username = account.address.to_string();
    account.settings = Some(match name {
        "pop" => ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint(995),
            outgoing: endpoint(465),
            username,
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
        "imap" => ServerSettings::Imap(ImapSettings {
            incoming: endpoint(993),
            outgoing: endpoint(465),
            username,
            auth: Auth::Password,
            sieve: None,
        }),
        "jmap" => ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.org/jmap".to_owned(),
            username,
            auth: Auth::Token,
            account_id: None,
        }),
        "graph" => ServerSettings::Graph(GraphSettings {
            mailbox: Some(EmailAddress::parse("team@example.org").unwrap()),
        }),
        _ => ServerSettings::Gmail(GmailSettings::default()),
    });
    store.apply(Event::AccountUpdated(account));
}

fn account(app: &mut Headless, label: &str) {
    app.press("role:button[Account]").unwrap();
    app.press(&format!("role:menuitemradio[{label}]")).unwrap();
}

fn setup(data: &Path) -> Headless {
    let mut app = start(data);
    app.send_host_event("two-accounts", json!(null)).unwrap();
    app.send_host_event("search-online", json!(true)).unwrap();
    app
}

fn open(app: &mut Headless) {
    app.press(ADVANCED).unwrap();
    app.wait_for(LOCAL).unwrap();
    app.wait_for(INCLUDE).unwrap();
}

fn calls(app: &mut Headless, expected: usize) {
    app.wait(SETTLED).unwrap();
    let calls = CALLS.lock().unwrap();
    assert_eq!(calls.len(), expected, "{calls:?}");
    for request in calls.iter() {
        assert_eq!(request.scope, SearchScope::Account(ACCOUNT));
        assert_eq!(request.criteria.subject.as_deref(), Some("Dome"));
        assert_eq!(request.criteria.text, None);
        assert!(request.remote);
    }
}

fn change_during(app: &mut Headless, action: &str, expected: usize) {
    app.send_host_event("change-during-search", json!(null))
        .unwrap();
    app.press(action).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    calls(app, expected);
    for stale in [
        TRY,
        MORE,
        REPEAT,
        "id:pane-mailbox >> text:Dome stale response",
    ] {
        assert!(!app.screen().matches(stale).unwrap(), "{stale}");
    }
    app.send_host_event("search-provider", json!("gmail"))
        .unwrap();
    app.wait_for(TRY).unwrap();
}

#[test]
fn server_search_requires_an_explicit_run_and_never_repeats_on_arrival() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("search-probe", json!(null)).unwrap();
    open(&mut app);
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    account(&mut app, "Ada");
    app.wait_for("text:/mail server for ada@example.org/")
        .unwrap();
    app.press(INCLUDE).unwrap();
    app.wait_for(SERVER).unwrap();
    app.press(SERVER).unwrap();
    app.wait_for("Enter a search term or choose a filter before searching the server.")
        .unwrap();
    app.type_text(SUBJECT_FIELD, "Dome").unwrap();
    app.type_text("label:Start date", "2025-02-29").unwrap();
    app.press(SERVER).unwrap();
    app.wait_for("Enter a valid date in YYYY-MM-DD format.")
        .unwrap();
    app.clear("label:Start date").unwrap();
    account(&mut app, "Ben");
    app.wait_for(LOCAL).unwrap();
    assert!(app.screen().enabled(INCLUDE).unwrap());
    app.press(INCLUDE).unwrap();
    account(&mut app, "All accounts");
    app.wait_for(LOCAL).unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    account(&mut app, "Ada");
    app.wait_for(LOCAL).unwrap();
    app.press(INCLUDE).unwrap();
    app.type_text(
        "label:Save as smart folder (leave blank to search once)",
        "Sky watch",
    )
    .unwrap();
    app.wait_for("The saved smart folder will search only on this device.")
        .unwrap();
    calls(&mut app, 0);
    app.press("role:button[Save and search server]").unwrap();
    app.wait_for("Device and servers · ada@example.org")
        .unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for(MORE).unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    calls(&mut app, 1);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let saved = db.saved_searches().unwrap();
    let search = &saved.first().unwrap().search;
    assert_eq!(search.scope, SearchScope::Account(ACCOUNT));
    assert!(!search.remote);
    app.press(MORE).unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome server history")
        .unwrap();
    calls(&mut app, 2);
    assert!(CALLS.lock().unwrap().last().unwrap().cursor.is_some());
    open(&mut app);
    app.press(INCLUDE).unwrap();
    app.press(SERVER).unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Dome server history", GONE)
        .unwrap();
    app.wait_for(REPEAT).unwrap();
    calls(&mut app, 3);
    assert!(CALLS.lock().unwrap().last().unwrap().cursor.is_none());
    app.send_host_event("search-online", json!(false)).unwrap();
    app.press(REPEAT).unwrap();
    app.wait_for(TRY).unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    calls(&mut app, 4);
    app.send_host_event("search-online", json!(true)).unwrap();
    app.press(TRY).unwrap();
    app.wait_for(REPEAT).unwrap();
    calls(&mut app, 5);
    app.wait_for(MORE).unwrap();
    // The engine can detect a stale provider before the UI sees the
    // settings event. A refused continuation must discard the old prefix.
    app.press(MORE).unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome server history")
        .unwrap();
    app.send_host_event("search-local", json!(true)).unwrap();
    app.press(MORE).unwrap();
    app.wait_for(TRY).unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Dome server history", GONE)
        .unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    calls(&mut app, 7);
    app.send_host_event("search-local", json!(false)).unwrap();
    app.press(TRY).unwrap();
    app.wait_for(MORE).unwrap();
    change_during(&mut app, MORE, 9);
    change_during(&mut app, TRY, 10);
    open(&mut app);
    app.press("role:button[Cancel]").unwrap();
    app.type_text("label:Search mail", "schedule").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.press("role:button[Clear search]").unwrap();
    app.press("id:pane-sidebar >> role:button[Sky watch]")
        .unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for_gone(REPEAT, GONE).unwrap();
    calls(&mut app, 10);
}

fn three_pages(data: &Path) -> Headless {
    let messages = (1..=135)
        .map(|uid| NewMessage {
            uid,
            subject: format!("Dome {uid:03}"),
            date: 1_700_000_000 - i64::from(uid),
            ..NewMessage::default()
        })
        .collect();
    let mut app = start_messages(data, messages, Idiom::Desktop);
    app.wait_for("id:pane-mailbox >> text:Dome 001").unwrap();
    app.send_host_event("two-accounts", json!(null)).unwrap();
    open(&mut app);
    account(&mut app, "Ada");
    app.type_text(SUBJECT_FIELD, "Dome").unwrap();
    app.press(INCLUDE).unwrap();
    app.wait_for(SERVER).unwrap();
    app
}

// The footer keeps focus while it says "Loading…". Its old label goes
// away at press time, before a network or local page is requested.
fn next_page(app: &mut Headless) {
    const LOADING: &str = "id:pane-mailbox >> role:button[Loading…]";
    app.wait_until("ready to continue the search", GONE, |screen| {
        screen.enabled(MORE) == Ok(true)
    })
    .unwrap();
    app.press(MORE).unwrap();
    app.wait_for(LOADING).unwrap();
    app.wait_for_gone(LOADING, GONE).unwrap();
}

#[test]
fn failed_server_pages_continue_locally_and_retry_from_the_first_page_only_on_request() {
    let dir = tempdir().unwrap();
    let mut app = three_pages(dir.path());
    app.send_host_event("track-pages", json!(null)).unwrap();
    app.send_host_event("search-online", json!(false)).unwrap();
    app.press(SERVER).unwrap();
    app.wait_for(TRY).unwrap();
    app.wait_for(MORE).unwrap();
    app.send_host_event("search-online", json!(true)).unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    next_page(&mut app);
    next_page(&mut app);
    app.wait_for_gone(MORE, GONE).unwrap();
    app.wait_for(TRY).unwrap();
    assert_eq!(SERVER_PAGES.lock().unwrap().as_slice(), &[(true, 50)]);

    // The first explicit retry starts over. Losing the server on page two
    // again keeps the next page local, even after connectivity returns.
    app.press(TRY).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for(MORE).unwrap();
    app.send_host_event("search-online", json!(false)).unwrap();
    next_page(&mut app);
    app.wait_for(TRY).unwrap();
    app.send_host_event("search-online", json!(true)).unwrap();
    next_page(&mut app);
    app.wait_for_gone(MORE, GONE).unwrap();
    app.wait_for(TRY).unwrap();
    app.press(TRY).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for(MORE).unwrap();
    assert_eq!(
        SERVER_PAGES.lock().unwrap().as_slice(),
        &[(true, 50), (true, 50), (false, 50), (true, 50)]
    );
}

#[test]
fn a_worker_target_conflict_keeps_paging_local_until_the_user_chooses_again() {
    let dir = tempdir().unwrap();
    let mut app = three_pages(dir.path());
    app.send_host_event("search-online", json!(true)).unwrap();
    app.send_host_event("search-conflict", json!(false))
        .unwrap();
    app.press(SERVER).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for(MORE).unwrap();
    assert_eq!(CONFLICT_CALLS.load(Ordering::SeqCst), 1);

    // A provider change reaches the worker before the UI. Its old settings
    // still appear eligible, even after the worker reconnects.
    app.send_host_event("search-conflict", json!(true)).unwrap();
    next_page(&mut app);
    app.wait_for(CHANGED).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome 001").unwrap();
    app.send_host_event("search-conflict", json!(false))
        .unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    app.wait(SETTLED).unwrap();
    assert!(!app.screen().matches(TRY).unwrap());
    assert!(!app.screen().matches(REPEAT).unwrap());
    next_page(&mut app);
    app.wait_for_gone(MORE, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    assert_eq!(CONFLICT_CALLS.load(Ordering::SeqCst), 2);

    // The same terms need a fresh explicit choice. Recheck the target
    // even on the first page of a later run.
    open(&mut app);
    app.press(INCLUDE).unwrap();
    app.press(SERVER).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for(MORE).unwrap();
    assert_eq!(CONFLICT_CALLS.load(Ordering::SeqCst), 3);
    app.send_host_event("search-conflict", json!(true)).unwrap();
    app.press(REPEAT).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait(SETTLED).unwrap();
    assert!(!app.screen().matches(TRY).unwrap());
    assert_eq!(CONFLICT_CALLS.load(Ordering::SeqCst), 4);
}

#[test]
fn phone_server_search_retries_only_the_shared_mailbox_chosen_among_namesakes() {
    let dir = tempdir().unwrap();
    let mut app = start_for(
        dir.path(),
        Some(NewMessage {
            uid: 1,
            subject: SUBJECT.to_owned(),
            ..NewMessage::default()
        }),
        Idiom::Phone,
    );
    app.wait_for("label:Search mail").unwrap();
    app.send_host_event("two-accounts", json!(true)).unwrap();
    app.send_host_event("search-probe", json!("phone")).unwrap();
    app.send_host_event("search-provider", json!("graph"))
        .unwrap();
    app.send_host_event("search-online", json!(false)).unwrap();
    open(&mut app);
    account(&mut app, "Ada · ben@example.org");
    app.wait_for("text:/mail server for ben@example.org/")
        .unwrap();
    app.type_text(SUBJECT_FIELD, "Dome").unwrap();
    app.press(INCLUDE).unwrap();
    app.wait_for(SERVER).unwrap();
    account(&mut app, "Ada · ada@example.org");
    app.wait_for(LOCAL).unwrap();
    app.wait_for("text:/mail server for team@example.org/")
        .unwrap();
    app.press(INCLUDE).unwrap();
    app.wait_for(SERVER).unwrap();
    assert_eq!(PHONE_CALLS.load(Ordering::SeqCst), 0);
    app.press(SERVER).unwrap();
    app.wait_for(TRY).unwrap();
    app.wait_for("Device and servers · team@example.org")
        .unwrap();
    app.wait_for("text:Dome schedule").unwrap();
    app.send_host_event("search-online", json!(true)).unwrap();
    app.send_host_event("indexed", json!(null)).unwrap();
    app.wait(SETTLED).unwrap();
    assert_eq!(PHONE_CALLS.load(Ordering::SeqCst), 1);
    app.press(TRY).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.wait_for("Device and servers · team@example.org")
        .unwrap();
    app.press("role:button[Clear search]").unwrap();
    app.wait_for_gone(REPEAT, GONE).unwrap();
    app.wait_for("text:Dome schedule").unwrap();
    open(&mut app);
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    app.press("role:button[Cancel]").unwrap();
    app.wait(SETTLED).unwrap();
    assert_eq!(PHONE_CALLS.load(Ordering::SeqCst), 2);
}

#[test]
fn clearing_a_temporary_search_does_not_reapprove_the_smart_folder_underneath() {
    const ROW: &str = "id:pane-sidebar >> role:button[Old server search]";
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("saved-conflict", json!(false)).unwrap();
    app.send_host_event("restore-search", json!(null)).unwrap();
    app.wait_for(ROW).unwrap();
    app.press(ROW).unwrap();
    app.wait_for(REPEAT).unwrap();
    for (worker_changed, expected) in [(false, 1), (true, 3)] {
        if worker_changed {
            // The worker saw a change before the store did. Its revocation
            // also survives a temporary search over this folder.
            app.send_host_event("saved-conflict", json!(true)).unwrap();
            app.press(REPEAT).unwrap();
            app.wait_for(CHANGED).unwrap();
            app.send_host_event("saved-conflict", json!(false)).unwrap();
        }
        app.type_text("label:Search mail", "Dome").unwrap();
        app.press_key("enter").unwrap();
        app.wait_for("On this device · all accounts").unwrap();
        if !worker_changed {
            app.send_host_event("search-provider", json!("graph"))
                .unwrap();
        }
        app.press("role:button[Clear search]").unwrap();
        app.wait_for(CHANGED).unwrap();
        app.wait_for("On this device · ada@example.org").unwrap();
        app.wait_for("id:pane-mailbox >> text:Dome schedule")
            .unwrap();
        app.wait(SETTLED).unwrap();
        assert!(!app.screen().matches(TRY).unwrap());
        assert!(!app.screen().matches(REPEAT).unwrap());
        assert_eq!(SAVED_CALLS.load(Ordering::SeqCst), expected);

        app.press("role:tab[Inbox]").unwrap();
        app.wait_for("id:pane-mailbox >> text:All accounts")
            .unwrap();
        app.press(ROW).unwrap();
        app.wait_for("Device and servers · team@example.org")
            .unwrap();
        app.wait_for(REPEAT).unwrap();
        app.wait(SETTLED).unwrap();
        assert_eq!(SAVED_CALLS.load(Ordering::SeqCst), expected + 1);
    }
}

#[test]
fn restored_server_folder_reopens_remotely_only_until_its_account_scope_changes() {
    const ROW: &str = "id:pane-sidebar >> role:button[Old server search]";
    const SAVE: &str = "role:button[Save]";
    const EDIT: &str = "role:menuitem[Edit smart folder…]";
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("restore-search", json!(null)).unwrap();
    app.wait_for(ROW).unwrap();
    app.right_click(ROW).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(SAVE).unwrap();
    app.wait_for("This smart folder includes server searches when supported. Changing its account scope makes it local.").unwrap();
    app.clear(SUBJECT_FIELD).unwrap();
    app.type_text(SUBJECT_FIELD, SUBJECT).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone(SUBJECT_FIELD, GONE).unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let read = || {
        db.saved_searches()
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
            .search
    };
    let saved = read();
    assert!(saved.remote);
    assert_eq!(saved.criteria.subject.as_deref(), Some(SUBJECT));
    assert_eq!(saved.scope, SearchScope::Account(ACCOUNT));
    app.press(ROW).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.send_host_event("search-provider", json!("graph"))
        .unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    assert!(!app.screen().matches(TRY).unwrap());
    app.press("role:tab[Inbox]").unwrap();
    app.wait_for_gone(REPEAT, GONE).unwrap();
    app.press(ROW).unwrap();
    app.wait_for("Device and servers · team@example.org")
        .unwrap();
    app.wait_for(REPEAT).unwrap();
    app.right_click(ROW).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(SAVE).unwrap();
    account(&mut app, "All accounts");
    app.wait_for("The saved smart folder will search only on this device.")
        .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone(SUBJECT_FIELD, GONE).unwrap();
    app.wait_for_gone(REPEAT, GONE).unwrap();
    let changed = read();
    assert_eq!(changed.scope, SearchScope::All);
    assert!(!changed.remote);
}

#[test]
fn local_filters_and_paused_or_reconfigured_accounts_reset_server_permission() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    open(&mut app);
    account(&mut app, "Ada");
    app.press(INCLUDE).unwrap();
    app.press("role:button[Original on this device]").unwrap();
    app.press("role:menuitemradio[Needs download]").unwrap();
    app.wait_for(LOCAL).unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    app.press("role:button[Original on this device]").unwrap();
    app.press("role:menuitemradio[Any]").unwrap();
    app.wait_for(LOCAL).unwrap();
    app.press(INCLUDE).unwrap();
    app.type_text("label:File name", "ledger.pdf").unwrap();
    app.wait_for(LOCAL).unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    app.clear("label:File name").unwrap();
    app.press(INCLUDE).unwrap();
    for provider in ["imap", "jmap", "graph"] {
        app.send_host_event("search-provider", json!(provider))
            .unwrap();
        app.wait_for(LOCAL).unwrap();
        assert!(app.screen().enabled(INCLUDE).unwrap());
        app.press(INCLUDE).unwrap();
        app.wait_for(SERVER).unwrap();
    }
    app.wait_for("text:/mail server for team@example.org/")
        .unwrap();
    app.send_host_event("search-provider", json!("pop"))
        .unwrap();
    app.wait_for("POP3 accounts support searches on this device only.")
        .unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    app.send_host_event("search-provider", json!("gmail"))
        .unwrap();
    app.wait_for(LOCAL).unwrap();
    app.press(INCLUDE).unwrap();
    worker(&mut app, ACCOUNT, failed(FailureKind::RateLimited), None);
    app.wait_for("This server has paused requests. You can still search on this device.")
        .unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
    worker(&mut app, ACCOUNT, SyncState::Idle, None);
    app.wait_for(LOCAL).unwrap();
    app.wait_for("text:/mail server for ada@example.org/")
        .unwrap();
    assert!(app.screen().enabled(INCLUDE).unwrap());
    worker(
        &mut app,
        ACCOUNT,
        failed(FailureKind::Unauthenticated),
        None,
    );
    app.wait_for("Sign in again to search this mail server.")
        .unwrap();
    assert!(!app.screen().enabled(INCLUDE).unwrap());
}

#[test]
fn an_unsearched_mailbox_reports_local_matches_and_requires_a_new_run_after_a_server_change() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.send_host_event("search-local", json!(true)).unwrap();
    open(&mut app);
    account(&mut app, "Ada");
    app.type_text(SUBJECT_FIELD, "Dome").unwrap();
    app.press(INCLUDE).unwrap();
    app.press(SERVER).unwrap();
    app.wait_for("No server folder was searched. Showing results from this device.")
        .unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    assert!(!app.shows("Device and servers · ada@example.org"));
    app.send_host_event("search-local", json!(false)).unwrap();
    app.press(TRY).unwrap();
    app.wait_for(REPEAT).unwrap();
    app.send_host_event("search-provider", json!("graph"))
        .unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for_gone(REPEAT, GONE).unwrap();
    app.wait_for("On this device · ada@example.org").unwrap();
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    assert!(!app.screen().matches(TRY).unwrap());
    open(&mut app);
    app.wait_for("text:/mail server for team@example.org/")
        .unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Dome")
    );
}
