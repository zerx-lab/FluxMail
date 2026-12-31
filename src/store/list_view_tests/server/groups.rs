//! Only one test records a group search. Unselected mailboxes and declined
//! requests must never reach either search backend.
use super::*;

const OPEN: &str = "role:button[Search a group of mailboxes…]";
const RUN: &str = "role:button[Search on device]";
const REMOTE: &str = "role:button[Search this server…]";
const BACK: &str = "role:button[Back]";
const ADA: &str = "label:Ada, ada@example.org";
const BEN: &str = "label:Ben, ben@example.org";
const HIT: &str = "label:ada@example.org, On this device · 1";
const FAIL: &str = "label:ben@example.org, Search failed · Open to retry";
const DEVICE: &str = "role:button[Back to device results]";
const AUTHORIZE: &str = "Search this server";
const NEW_GROUP: &str = "label:Group name";
const SAVE: &str = "role:button[Save group]";
const SAVED: &str = "Group saved on this device.";

thread_local! {
    static RECORD: Cell<bool> = const { Cell::new(false) };
    static FAIL_NEXT: Cell<bool> = const { Cell::new(false) };
    static DEFAULT: RefCell<Option<String>> = const { RefCell::new(None) };
    static DELAY_CHECK: Cell<Option<Receiver<()>>> = const { Cell::new(None) };
    static RELEASE_CHECK: Cell<Option<Sender<()>>> = const { Cell::new(None) };
    static TRACK_DELAYED: Cell<bool> = const { Cell::new(false) };
}
static LOG: Mutex<Vec<Search>> = Mutex::new(Vec::new());
static PRIMARY_REMOTE: AtomicU32 = AtomicU32::new(0);
static DELAYED_REMOTE: AtomicU32 = AtomicU32::new(0);
static WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct Checking;

impl Drop for Checking {
    fn drop(&mut self) {
        // Closing the whole editor can drop the pending check.
        WAITING.store(false, Ordering::SeqCst);
    }
}

pub(super) fn fixture(store: Store) {
    on_host_event("group-primary", |target| {
        DEFAULT.replace(target.as_str().map(str::to_owned));
    });
    on_host_event("group-hold-check", |_| {
        let (release, check) = async_channel::bounded(1);
        TRACK_DELAYED.set(true);
        DELAY_CHECK.set(Some(check));
        RELEASE_CHECK.set(Some(release));
    });
    on_host_event("group-release-check", |_| drop(RELEASE_CHECK.take()));
    on_host_event("group-probe", move |_| {
        let mut private = store.accounts().into_iter().next().unwrap();
        private.id = AccountId::new(3);
        private.display_name = "Private".to_owned();
        private.address = EmailAddress::parse("home@example.org").unwrap();
        store.apply(Event::AccountAdded(private));
        RECORD.set(true);
        FAIL_NEXT.set(true);
    });
}

pub(in crate::store::list_view_tests) fn default_target(
    query: &Query,
) -> Option<BoxFuture<Result<Response, Failure>>> {
    if !matches!(query, Query::TransferMailbox(ACCOUNT)) {
        return None;
    }
    let id = DEFAULT.with_borrow(Clone::clone)?;
    let hold = DELAY_CHECK.take();
    Some(Box::pin(async move {
        if let Some(check) = hold {
            let _checking = Checking;
            WAITING.store(true, Ordering::SeqCst);
            assert!(check.recv().await.is_err());
        }
        Ok(Response::TransferMailbox(fluxmail_proto::TransferMailbox {
            address: EmailAddress::parse("ada@example.org").unwrap(),
            delegate: Some(fluxmail_proto::TransferDelegate::Jmap(id)),
        }))
    }))
}

pub(in crate::store::list_view_tests) fn probe(search: &Search) -> bool {
    if search.remote && DEFAULT.with_borrow(Option::is_some) {
        let calls = if TRACK_DELAYED.get() {
            &DELAYED_REMOTE
        } else {
            &PRIMARY_REMOTE
        };
        calls.fetch_add(1, Ordering::SeqCst);
    }
    if !RECORD.get() {
        return false;
    }
    LOG.lock().unwrap().push(search.clone());
    search.scope == SearchScope::Account(OTHER) && !search.remote && FAIL_NEXT.replace(false)
}

fn choose(app: &mut Headless) {
    open(app);
    app.type_text(SUBJECT_FIELD, "Dome").unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(RUN).unwrap();
}

fn ask(app: &mut Headless) {
    let before = app.screen().dialogs().len();
    app.press(REMOTE).unwrap();
    app.wait_until("group consent", GONE, |s| s.dialogs().len() > before)
        .unwrap();
}

fn answer(app: &mut Headless, label: &str) {
    app.answer_dialog(DialogAnswer::Press(label.to_owned()))
        .unwrap();
    app.wait(SETTLED).unwrap();
}

#[test]
fn failing_mailbox_does_not_block_a_peer_or_extend_its_server_permission() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.answer_dialogs_myself();
    app.send_host_event("group-probe", json!(null)).unwrap();
    choose(&mut app);
    app.wait_for("label:Private, home@example.org").unwrap();
    app.press(ADA).unwrap();
    app.press(BEN).unwrap();
    app.press(RUN).unwrap();
    app.wait_for(HIT).unwrap();
    app.wait_for(FAIL).unwrap();
    assert_eq!(LOG.lock().unwrap().len(), 2);
    app.press(FAIL).unwrap();
    app.press("role:button[Retry on device]").unwrap();
    app.wait_for("ben@example.org · On this device · 0")
        .unwrap();
    app.press(BACK).unwrap();
    app.press(HIT).unwrap();
    ask(&mut app);
    assert!(
        app.pending_dialog()
            .unwrap()
            .title
            .as_deref()
            .is_some_and(|title| title.contains("ada@example.org"))
    );
    answer(&mut app, "Cancel");
    assert_eq!(LOG.lock().unwrap().len(), 3);
    app.send_host_event("search-online", json!(false)).unwrap();
    ask(&mut app);
    answer(&mut app, AUTHORIZE);
    app.wait_for("ada@example.org · Partial results · 1")
        .unwrap();
    app.press(DEVICE).unwrap();
    app.wait_for("ada@example.org · On this device · 1")
        .unwrap();
    app.send_host_event("search-online", json!(true)).unwrap();
    ask(&mut app);
    answer(&mut app, AUTHORIZE);
    app.wait_for("ada@example.org · Device and server · 1")
        .unwrap();
    app.press(BACK).unwrap();
    app.wait_for("label:ben@example.org, On this device · 0")
        .unwrap();
    app.press("role:button[Search again on device]").unwrap();
    app.wait_for(HIT).unwrap();
    app.wait_for("label:ben@example.org, On this device · 0")
        .unwrap();
    app.press(HIT).unwrap();
    ask(&mut app);
    app.send_host_event("search-provider", json!("graph"))
        .unwrap();
    answer(&mut app, AUTHORIZE);
    app.wait_for("text:/This mailbox or group changed/")
        .unwrap();
    let log = LOG.lock().unwrap().clone();
    assert_eq!(log.len(), 7, "{log:?}");
    assert_eq!(log.iter().filter(|q| q.remote).count(), 2);
    for query in log {
        assert_eq!(query.criteria.subject.as_deref(), Some("Dome"));
        assert!(
            query.scope == SearchScope::Account(ACCOUNT)
                || !query.remote && query.scope == SearchScope::Account(OTHER)
        );
    }
}

#[test]
fn saved_phone_choices_survive_restart_and_exclude_switched_delegations() {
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
    app.send_host_event("search-provider", json!("graph"))
        .unwrap();
    choose(&mut app);
    app.press("label:Ada, ada@example.org → team@example.org")
        .unwrap();
    app.press("label:Ada, ben@example.org").unwrap();
    app.type_text(NEW_GROUP, "Work").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for(SAVED).unwrap();
    drop(app);

    let mut app = reopen_list(dir.path(), Idiom::Phone);
    app.wait_for("label:Search mail").unwrap();
    app.send_host_event("two-accounts", json!(null)).unwrap();
    choose(&mut app);
    app.press("label:Saved groups, New group").unwrap();
    app.press("role:menuitemradio[Work]").unwrap();
    app.wait_for("text:/Unavailable mailboxes · 1/").unwrap();
    app.press(RUN).unwrap();
    app.wait_for("label:ben@example.org, On this device · 0")
        .unwrap();
    app.wait_for_gone(HIT, GONE).unwrap();
    app.press(BACK).unwrap();
    app.press(ADA).unwrap();
    app.press("role:button[Update group]").unwrap();
    app.wait_for(SAVED).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete group".to_owned()));
    app.press("role:button[Delete group]").unwrap();
    app.wait_for_gone("label:/Saved groups,/", GONE).unwrap();
    app.press(BACK).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Dome")
    );
}

#[test]
fn device_pages_are_independent_and_do_not_reuse_the_single_server_switch() {
    let dir = tempdir().unwrap();
    let mut app = three_pages(dir.path());
    app.press(OPEN).unwrap();
    app.press(ADA).unwrap();
    app.press(RUN).unwrap();
    let first = "label:ada@example.org, On this device · 50+";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    app.wait_for("label:/Dome 001,/").unwrap();
    app.press("role:button[Next page]").unwrap();
    app.wait_for("label:/Dome 051,/").unwrap();
    app.press(BACK).unwrap();
    let second = "label:ada@example.org, Page 2 · On this device · 50+";
    app.wait_for(second).unwrap();
    app.press(second).unwrap();
    app.press("role:button[Previous page]").unwrap();
    app.wait_for("label:/Dome 001,/").unwrap();
    app.press(BACK).unwrap();
    app.press(BACK).unwrap();
    app.press(BACK).unwrap();
    app.wait_for(LOCAL).unwrap();
}

#[test]
fn removing_an_account_requires_review_and_a_remaining_result_opens_the_original() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    choose(&mut app);
    app.press(ADA).unwrap();
    app.press(BEN).unwrap();
    app.send_host_event("remove-other", json!(null)).unwrap();
    app.press(RUN).unwrap();
    app.wait_for("text:/This mailbox or group changed/")
        .unwrap();
    app.press(RUN).unwrap();
    app.wait_for(HIT).unwrap();
    app.press(HIT).unwrap();
    app.wait_for("label:/Dome schedule,/").unwrap();
    app.press("label:/Dome schedule,/").unwrap();
    app.wait_for("role:tab[Dome schedule]").unwrap();
    app.wait_for_gone(REMOTE, GONE).unwrap();
}

#[test]
fn resolving_a_new_server_default_cannot_reuse_group_membership_or_permission() {
    let dir = tempdir().unwrap();
    let mut app = setup(dir.path());
    app.answer_dialogs_myself();
    app.send_host_event("search-provider", json!("jmap"))
        .unwrap();
    choose(&mut app);
    let waiting = "label:/Ada, ada@example.org · Sync to identify/";
    app.wait_for_gone("text:/Checking default mailboxes/", GONE)
        .unwrap();
    app.wait_for(waiting).unwrap();
    assert!(!app.screen().enabled(waiting).unwrap());
    app.press(BACK).unwrap();
    app.send_host_event("group-primary", json!("primary-team"))
        .unwrap();
    app.press(OPEN).unwrap();
    let work = "label:Ada, ada@example.org → primary-team";
    app.wait_for(work).unwrap();
    app.press(work).unwrap();
    app.type_text(NEW_GROUP, "Office").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for(SAVED).unwrap();
    app.press(RUN).unwrap();
    let result = "label:ada@example.org → primary-team, On this device · 1";
    app.wait_for(result).unwrap();
    app.press(result).unwrap();
    ask(&mut app);
    assert!(
        app.pending_dialog()
            .unwrap()
            .title
            .as_deref()
            .unwrap()
            .contains("primary-team")
    );
    // The account id, login, settings and UI epoch all stay the same.
    app.send_host_event("group-primary", json!("private"))
        .unwrap();
    answer(&mut app, AUTHORIZE);
    app.wait_for("text:/This mailbox or group changed/")
        .unwrap();
    assert_eq!(PRIMARY_REMOTE.load(Ordering::SeqCst), 0);
    for _ in 0..3 {
        app.press(BACK).unwrap();
    }
    app.press(OPEN).unwrap();
    app.wait_for("label:Ada, ada@example.org → private")
        .unwrap();
    app.press("label:Saved groups, New group").unwrap();
    app.press("role:menuitemradio[Office]").unwrap();
    app.wait_for("text:/Unavailable mailboxes · 1/").unwrap();
    assert!(!app.screen().enabled(RUN).unwrap());
}

fn wait_for_check(app: &mut Headless) {
    app.wait_until("checking the authorized mailbox", GONE, |_| {
        WAITING.load(Ordering::SeqCst)
    })
    .unwrap();
}

fn release_check(app: &mut Headless) {
    app.send_host_event("group-release-check", json!(null))
        .unwrap();
    app.wait_until("mailbox check finished", GONE, |_| {
        !WAITING.load(Ordering::SeqCst)
    })
    .unwrap();
}

#[test]
fn a_waiting_default_check_cannot_send_after_its_mailbox_or_permission_is_left() {
    const TEAM: &str = "label:ada@example.org → support, On this device · 50+";
    const SECOND: &str = "label:ben@example.org, On this device · 0";
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Exit {
        Device,
        Other,
        Again,
        Close,
        Changed,
        Paused,
        Reapproved,
    }
    use Exit::*;
    for action in [Device, Other, Again, Close, Changed, Paused, Reapproved] {
        let dir = tempdir().unwrap();
        let mut app = three_pages(dir.path());
        app.send_host_event("search-online", json!(true)).unwrap();
        app.answer_dialogs_myself();
        app.send_host_event("search-provider", json!("jmap"))
            .unwrap();
        app.send_host_event("group-primary", json!("support"))
            .unwrap();
        app.press(OPEN).unwrap();
        let account = "label:Ada, ada@example.org → support";
        app.wait_for(account).unwrap();
        app.press(account).unwrap();
        app.press(BEN).unwrap();
        app.press(RUN).unwrap();
        app.wait_for(SECOND).unwrap();
        app.wait_for(TEAM).unwrap();
        app.press(TEAM).unwrap();
        app.send_host_event("group-hold-check", json!(null))
            .unwrap();
        ask(&mut app);
        app.answer_dialog(DialogAnswer::Press(AUTHORIZE.to_owned()))
            .unwrap();
        wait_for_check(&mut app);
        app.wait_for(DEVICE).unwrap();
        match action {
            Device | Reapproved => {
                app.press(DEVICE).unwrap();
                app.wait_for("ada@example.org → support · On this device · 50+")
                    .unwrap();
                if action == Reapproved {
                    ask(&mut app);
                    app.answer_dialog(DialogAnswer::Press(AUTHORIZE.to_owned()))
                        .unwrap();
                    app.wait_for("ada@example.org → support · Device and server · 50+")
                        .unwrap();
                }
            }
            Other => {
                app.press(BACK).unwrap();
                app.press(SECOND).unwrap();
                app.wait_for("ben@example.org · On this device · 0")
                    .unwrap();
                // Returning to the same mailbox must not revive its old approval.
                app.press(BACK).unwrap();
                app.wait_for(TEAM).unwrap();
                app.press(TEAM).unwrap();
                app.wait_for("ada@example.org → support · On this device · 50+")
                    .unwrap();
            }
            Again => {
                app.press(BACK).unwrap();
                app.press("role:button[Search again on device]").unwrap();
                app.wait_for(TEAM).unwrap();
            }
            Close => {
                for _ in 0..3 {
                    app.press(BACK).unwrap();
                }
                app.press_key("escape").unwrap();
                app.wait_for_gone(LOCAL, GONE).unwrap();
            }
            Changed => {
                for provider in ["graph", "jmap"] {
                    app.send_host_event("search-provider", json!(provider))
                        .unwrap();
                }
                app.wait_for("text:/This mailbox or group changed/")
                    .unwrap();
            }
            Paused => worker(&mut app, ACCOUNT, failed(FailureKind::RateLimited), None),
        }
        release_check(&mut app);
        if action == Paused {
            app.wait_for("ada@example.org → support · On this device · 50+")
                .unwrap();
        } else if action == Reapproved {
            app.press(BACK).unwrap();
            let first = "label:ada@example.org → support, Device and server · 50+";
            app.wait_for(first).unwrap();
            app.press(first).unwrap();
            // The last confirmed page stays readable while the next page is
            // checked. Opening a message dismisses the editor without Back.
            app.send_host_event("group-hold-check", json!(null))
                .unwrap();
            app.press("role:button[Next page]").unwrap();
            wait_for_check(&mut app);
            app.press("label:/Dome 001,/").unwrap();
            app.wait_for("role:tab[Dome 001]").unwrap();
            release_check(&mut app);
        }
        assert_eq!(
            DELAYED_REMOTE.swap(0, Ordering::SeqCst),
            u32::from(action == Reapproved),
            "{action:?}"
        );
    }
}
