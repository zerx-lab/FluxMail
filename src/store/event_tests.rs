//! What the store makes of the engine's events and late answers. The engine
//! is scripted, and holds some answers back until the test releases them.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    future::ready,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    Bytes, Contact, ContactFields, ContactId, ContactPhoto, MailboxId, OperationKind, UndoOutcome,
    UndoneMove,
};
use nsh_core::{
    platform::{Idiom, Os},
    storage::{StorageBackend, StorageChange},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::{backend::Backend, nav::Nav, ui};

const ACCOUNT: AccountId = AccountId::new(1);
const OTHER: AccountId = AccountId::new(2);
const MESSAGE: MessageId = MessageId::new(42);
const SECOND: MessageId = MessageId::new(43);
const LARGE: MessageId = MessageId::new(44);
const INBOX: MailboxId = MailboxId::new(1);
const ARCHIVE: MailboxId = MailboxId::new(2);
const GRACE: &str = "grace@example.org";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01";
const NOT_SAVED: &str = "Couldn’t save settings";
const WAITING: &str = "Undoing once the server finishes the change";
const NOT_UNDONE: &str = "Couldn’t undo the mail change";
const DISMISS: &str = "role:button[Dismiss notification]";
const LONG: Duration = Duration::from_secs(5);

struct Scripted {
    sending: RefCell<Option<OutboxItem>>,
    sender: Sender<Event>,
    events: Receiver<Event>,
    /// Open while the engine holds its answers back.
    held: (Sender<()>, Receiver<()>),
    /// The messages a change to the server holds.
    moving: RefCell<Vec<MessageId>>,
    /// Grace's photo is gone from the contacts.
    changed: Cell<bool>,
    /// The photo lookups since then.
    lookups: Signal<u32>,
    undos: Signal<u32>,
    /// The messages an undo put back.
    returned: Signal<Vec<i64>>,
    /// The site icons asked for.
    icons: Signal<u32>,
    reads: Signal<Vec<(i64, bool)>>,
    picture_queries: Signal<Vec<String>>,
}

impl Scripted {
    fn emit(&self, event: Event) {
        self.sender.try_send(event).unwrap();
    }

    /// The server is moving `moving`, each on its own, and did not take the
    /// move of those that `failed` names.
    fn set_moving(&self, moving: &[MessageId], failed: &[MessageId]) {
        self.moving.replace(moving.to_vec());
        self.emit(Event::PendingOperationsChanged {
            account: ACCOUNT,
            operations: moving
                .iter()
                .map(|&message| {
                    let failed = failed.contains(&message);
                    PendingOperation {
                        id: OperationId::new(message.get()),
                        account: ACCOUNT,
                        kind: OperationKind::MoveMessages,
                        messages: vec![message],
                        mailbox: Some(ARCHIVE),
                        attempts: u32::from(failed),
                        failure: failed.then(|| "the connection was lost".to_owned()),
                    }
                })
                .collect(),
        });
    }
}

fn reminder(message: MessageId, account: AccountId) -> ReplyReminder {
    ReplyReminder {
        message,
        account,
        due: 0,
        fired: true,
    }
}

fn unavailable<T>() -> Result<T, Failure> {
    Err(Failure::new(FailureKind::Unavailable, "not scripted"))
}

impl Backend for Scripted {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let held = self.held.1.clone();
        let answer = match query {
            Query::ReaderBody { id, local_only } => {
                self.reads
                    .update(|reads| reads.push((id.get(), local_only)));
                return Box::pin(async move {
                    held.recv().await.ok();
                    let mut body: MessageBody = serde_json::from_value(serde_json::json!({
                        "id": id, "cc": [], "bcc": [], "reply_to": [], "attachments": []
                    }))
                    .unwrap();
                    if id == LARGE {
                        let mut text = String::with_capacity(BODY_CACHE_BYTES);
                        text.push_str("invoice");
                        body.text = Some(text);
                    }
                    Ok(Response::ReaderBody(Some(body)))
                });
            }
            // The app asks more than once as it starts.
            Query::ContactsByEmail { address } if address != GRACE => {
                Response::ContactsByEmail(Vec::new())
            }
            Query::ContactsByEmail { .. } => {
                let changed = self.changed.get();
                if changed {
                    self.lookups.update(|lookups| *lookups += 1);
                }
                return Box::pin(async move {
                    if changed {
                        held.recv().await.ok();
                        return Ok(Response::ContactsByEmail(Vec::new()));
                    }
                    Ok(Response::ContactsByEmail(vec![Contact {
                        id: ContactId::new(1),
                        fields: ContactFields {
                            photo: Some(ContactPhoto {
                                media_type: "image/png".to_owned(),
                                data: Bytes(PNG.to_vec()),
                            }),
                            ..ContactFields::default()
                        },
                        uid: "grace".to_owned(),
                        collected: false,
                        uses: 0,
                        last_used: None,
                        source: None,
                    }]))
                });
            }
            Query::ReplyReminders => Response::ReplyReminders(vec![
                reminder(MESSAGE, ACCOUNT),
                reminder(MessageId::new(50), OTHER),
            ]),
            Query::Accounts => {
                if let Some(item) = self.sending.take() {
                    self.emit(Event::OutboxRemoved { id: item.id });
                    self.emit(Event::MessageSent {
                        id: item.id,
                        account: item.account,
                    });
                }
                Response::Accounts(Vec::new())
            }
            Query::MessageSummary { id: MESSAGE } => Response::MessageSummary(
                serde_json::from_value(serde_json::json!({
                    "id": MESSAGE, "account": ACCOUNT, "mailbox": INBOX, "thread": 1,
                    "subject": "invoice", "to": [], "cc": [], "date": 1, "size": 512,
                    "keywords": [], "flags": fluxmail_proto::MessageFlags::default()
                }))
                .unwrap(),
            ),
            Query::Outbox => Response::Outbox(self.sending.borrow().iter().cloned().collect()),
            Query::Mailboxes => Response::Mailboxes(Vec::new()),
            Query::SyncStates => Response::SyncStates(Vec::new()),
            Query::DomainPictures { domains } => {
                self.picture_queries
                    .update(|asked| asked.extend(domains.iter().cloned()));
                if domains.iter().any(|name| name == "broken.example") {
                    return Box::pin(ready(unavailable()));
                }
                return Box::pin(async move {
                    if domains.iter().any(|name| name == "late.example") {
                        held.recv().await.ok();
                    }
                    Ok(Response::DomainPictures(
                        domains
                            .into_iter()
                            .map(|domain| {
                                let logo = (domain == "late.example" || domain == "known.example")
                                    .then(|| fluxmail_proto::SenderLogo {
                                        domain: domain.clone(),
                                        selector: "default".into(),
                                        svg: Bytes(b"<svg/>".to_vec()),
                                        verified: false,
                                        certificate: None,
                                    });
                                fluxmail_proto::DomainPictures {
                                    domain,
                                    logo,
                                    icon: None,
                                }
                            })
                            .collect(),
                    ))
                });
            }
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            _ => return Box::pin(ready(unavailable())),
        };
        Box::pin(ready(Ok(answer)))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        let moves = match command {
            Command::UndoMessageMoves { moves } => moves,
            Command::FetchSiteIcon { .. } => {
                self.icons.update(|icons| *icons += 1);
                return Box::pin(ready(Ok(())));
            }
            _ => return Box::pin(ready(unavailable())),
        };
        self.undos.update(|undos| *undos += 1);
        let undone = moves
            .into_iter()
            .map(|moved| UndoneMove {
                message: moved.message,
                outcome: if self.moving.borrow().contains(&moved.message) {
                    UndoOutcome::Busy
                } else {
                    self.returned
                        .update(|returned| returned.push(moved.message.get()));
                    UndoOutcome::Undone
                },
            })
            .collect();
        self.emit(Event::MessageMovesUndone(undone));
        Box::pin(ready(Ok(())))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

thread_local! {
    /// The store opens its backend through a plain function.
    static ENGINE: RefCell<Option<Rc<Scripted>>> = const { RefCell::new(None) };
}

#[component]
fn Probe() -> impl IntoElement {
    probe_with_queue(None)
}

fn probe_with_queue(sending: Option<OutboxItem>) -> impl IntoElement {
    let (sender, events) = async_channel::unbounded();
    let lookups = signal(0);
    let undos = signal(0);
    let returned = signal(Vec::new());
    let icons = signal(0);
    let reads = signal(Vec::new());
    let picture_queries = signal(Vec::new());
    let engine = Rc::new(Scripted {
        sending: RefCell::new(sending),
        sender,
        events,
        held: async_channel::unbounded(),
        moving: RefCell::default(),
        changed: Cell::new(false),
        lookups,
        undos,
        returned,
        icons,
        reads,
        picture_queries,
    });
    ENGINE.set(Some(Rc::clone(&engine)));
    let store = Store::start(|| {
        let engine = ENGINE.with_borrow(Clone::clone).unwrap();
        Box::pin(ready(Ok(engine as SharedBackend)))
    });
    let prefs = Preferences::load();
    provide_context(store);
    provide_context(prefs);
    provide_context(Nav::new());
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);

    let body = signal("unread");
    let pictures = signal(false);
    let broken = signal(false);
    on_host_event("pictures", move |_| pictures.set(true));
    on_host_event("broken", move |_| broken.set(true));
    on_host_event("prefetch", move |_| {
        store.prefetch_bodies(vec![(MESSAGE, 0), (LARGE, 9 * 1024 * 1024), (SECOND, 1024)]);
    });
    on_host_event("open large", move |_| {
        spawn(async move {
            if let Ok(mail) = store.body(LARGE).await
                && mail.text.as_deref() == Some("invoice")
                && store.cached_body(LARGE).is_none()
                && store.cached_body(SECOND).is_some()
            {
                body.set("read without evicting the small neighbor");
            }
        });
    });
    on_host_event("read", move |_| {
        body.set("loading");
        spawn(async move {
            let read = store.body(MESSAGE).await;
            body.set(if read.is_ok() { "loaded" } else { "failed" });
        });
    });
    on_host_event("check body cache", move |_| {
        body.set(if store.cached_body(MESSAGE).is_some() {
            "cached"
        } else {
            "absent"
        });
    });
    let undo = move |messages: &[MessageId]| {
        store.undo_move(&MoveReceipt {
            moves: messages
                .iter()
                .map(|&message| Moved {
                    message,
                    from: INBOX,
                    to: ARCHIVE,
                    junk_keywords: None,
                })
                .collect(),
            kind: MoveKind::Archived,
        });
    };
    on_host_event("undo", move |_| undo(&[MESSAGE]));
    on_host_event("undo both", move |_| undo(&[MESSAGE, SECOND]));
    on_host_event("favorite", move |_| {
        store.toggle_favorite(ContactId::new(1));
    });
    on_host_event("engine", move |what| match what.as_str().unwrap() {
        "withdraws logo" => engine.emit(Event::SenderLogoChanged {
            domain: "late.example".to_owned(),
            logo: None,
        }),
        "removes the other account" => engine.emit(Event::AccountRemoved { id: OTHER }),
        "removes the owner" => engine.emit(Event::AccountRemoved { id: ACCOUNT }),
        "removes the message" => engine.emit(Event::MessagesRemoved { ids: vec![MESSAGE] }),
        "changes the contacts" => {
            engine.changed.set(true);
            engine.emit(Event::ContactsChanged);
        }
        "moves the message" => engine.set_moving(&[MESSAGE], &[]),
        "moves both messages" => engine.set_moving(&[MESSAGE, SECOND], &[]),
        "loses the second move" => engine.set_moving(&[MESSAGE, SECOND], &[SECOND]),
        "has moved the message" => engine.set_moving(&[], &[]),
        "holds the message without a word" => {
            engine.moving.replace(vec![MESSAGE]);
        }
        "answers" => {
            engine.held.0.close();
        }
        other => panic!("{other}"),
    });

    view()
        .flex_1()
        .child(text(move || {
            format!("Reminders: {}", store.fired_reminders())
        }))
        .child(text(move || format!("Body: {}", body.get())))
        .child(text(move || format!("Reads: {:?}", reads.get())))
        .child(text(move || {
            let tasks = store.recent_tasks();
            let Some(task) = tasks.first() else {
                return String::new();
            };
            format!(
                "{:?} {} to {}, pending {}",
                task.outcome,
                task.subject,
                task.recipients,
                store.outbox().len()
            )
        }))
        .child(text(move || {
            if broken.get() {
                return format!(
                    "Failed picture: {}",
                    store.avatar("a@broken.example", true, true).is_some()
                );
            }
            if !pictures.get() {
                return String::new();
            }
            let late = store.avatar("a@late.example", true, false).is_some();
            let known = store.avatar("a@known.example", true, false).is_some();
            let also = store.avatar("b@known.example", true, false).is_some();
            format!("Pictures: {late} {known} {also}")
        }))
        .child(text(move || {
            picture_queries.with(|asked| {
                format!(
                    "Domains: {} {} {}",
                    asked.iter().filter(|name| *name == "late.example").count(),
                    asked.iter().filter(|name| *name == "known.example").count(),
                    asked
                        .iter()
                        .filter(|name| *name == "broken.example")
                        .count()
                )
            })
        }))
        .child(text(move || {
            let shown = store.avatar(GRACE, true, true).is_some();
            format!("Photo: {}", if shown { "shown" } else { "none" })
        }))
        .child(text(move || format!("Icons: {}", icons.get())))
        .child(text(move || format!("Lookups: {}", lookups.get())))
        .child(text(move || format!("Undos: {}", undos.get())))
        .child(text(move || {
            let returned: Vec<String> = returned.get().iter().map(i64::to_string).collect();
            if returned.is_empty() {
                "Returned: none".to_owned()
            } else {
                format!("Returned: {}", returned.join("+"))
            }
        }))
        .child(ui::notification_layer(store.notifications(), None))
}

fn start(storage: Option<Arc<dyn StorageBackend>>) -> Headless {
    start_probe(Root::of::<Probe>(), storage)
}

fn start_probe(root: Root, storage: Option<Arc<dyn StorageBackend>>) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(root.translations(crate::i18n::translations()))
    };
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.storage = storage;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Reminders: 2").unwrap();
    app
}

fn tell(app: &mut Headless, name: &str) {
    app.send_host_event(name, nsh_core::JsonValue::Null)
        .unwrap();
}

fn engine(app: &mut Headless, what: &str) {
    app.send_host_event("engine", serde_json::json!(what))
        .unwrap();
}

#[test]
fn a_send_that_finishes_during_startup_keeps_its_subject_and_leaves_the_queue() {
    #[component]
    fn Sending() -> impl IntoElement {
        let item = serde_json::from_value(serde_json::json!({
            "id": 91, "compose": 4, "account": ACCOUNT, "kind": "send", "subject": "Budget",
            "to": [{"address": "team@example.org"}], "queued_at": 1, "state": OutboxState::Working
        }))
        .unwrap();
        probe_with_queue(Some(item))
    }
    let mut app = start_probe(Root::of::<Sending>(), None);
    app.wait_for("Sent Budget to team@example.org, pending 0")
        .unwrap();
}

#[test]
fn a_late_local_logo_lookup_cannot_undo_an_event_or_hold_up_the_inbox() {
    let mut app = start(None);
    app.wait_for("Domains: 0 0 0").unwrap();
    tell(&mut app, "pictures");
    app.wait_for("Domains: 1 1 0").unwrap();
    engine(&mut app, "withdraws logo");
    engine(&mut app, "removes the other account");
    app.wait_for("Reminders: 1").unwrap();
    engine(&mut app, "answers");
    app.wait_for("Pictures: false true true").unwrap();
    app.settle();
    assert!(app.shows("Pictures: false true true"));
    assert!(app.shows("Domains: 1 1 0"));
    assert!(app.shows("Icons: 0"));
}

#[test]
fn a_failed_picture_lookup_keeps_mail_available_without_contacting_the_site() {
    let mut app = start(None);
    tell(&mut app, "broken");
    app.wait_for("Domains: 0 0 1").unwrap();
    app.settle();
    assert!(app.shows("Failed picture: false"));
    assert!(app.shows("Icons: 0"));
    engine(&mut app, "removes the other account");
    app.wait_for("Reminders: 1").unwrap();
}

#[test]
fn only_known_small_neighbors_are_prefetched_but_a_large_message_can_still_be_read() {
    let mut app = start(None);
    engine(&mut app, "answers");
    tell(&mut app, "prefetch");
    app.wait_for("Reads: [(43, true)]").unwrap();
    tell(&mut app, "open large");
    app.wait_for("Body: read without evicting the small neighbor")
        .unwrap();
    assert!(app.shows("Reads: [(43, true), (44, false)]"));
}

#[test]
fn a_body_still_loads_when_another_account_is_removed() {
    let mut app = start(None);
    tell(&mut app, "read");
    app.wait_for("Body: loading").unwrap();
    engine(&mut app, "removes the other account");
    app.wait_for("Reminders: 1").unwrap();
    assert!(app.shows("Body: loading"));
    engine(&mut app, "answers");
    app.wait_for("Body: loaded").unwrap();
    tell(&mut app, "check body cache");
    app.wait_for("Body: cached").unwrap();
}

#[test]
fn a_late_body_from_a_removed_account_never_reaches_the_reader_or_cache() {
    let mut app = start(None);
    tell(&mut app, "read");
    app.wait_for("Reads: [(42, false)]").unwrap();
    engine(&mut app, "removes the owner");
    app.wait_for("Reminders: 1").unwrap();
    engine(&mut app, "answers");
    app.wait_for("Body: failed").unwrap();
    tell(&mut app, "check body cache");
    app.wait_for("Body: absent").unwrap();
}

#[test]
fn fired_reminders_go_with_their_account_and_their_message() {
    let mut app = start(None);
    engine(&mut app, "removes the other account");
    app.wait_for("Reminders: 1").unwrap();
    engine(&mut app, "removes the message");
    app.wait_for("Reminders: 0").unwrap();
}

#[test]
fn a_photo_stays_until_the_changed_contacts_answer() {
    let mut app = start(None);
    app.wait_for("Photo: shown").unwrap();
    engine(&mut app, "changes the contacts");
    app.wait_for("Lookups: 1").unwrap();
    assert!(app.shows("Photo: shown"));
    // No site hears of a sender who has a photo.
    assert!(app.shows("Icons: 0"));
    engine(&mut app, "answers");
    app.wait_for("Photo: none").unwrap();
    app.wait_for("Icons: 1").unwrap();
}

#[test]
fn an_undo_waits_for_the_running_move_and_then_says_it_is_done() {
    let mut app = start(None);
    engine(&mut app, "moves the message");
    tell(&mut app, "undo");
    app.wait_for(WAITING).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows("Undos: 1"));
    engine(&mut app, "has moved the message");
    app.wait_for("Mail change undone").unwrap();
    assert!(app.shows("Undos: 2"));
}

#[test]
fn an_undo_of_a_message_no_listed_change_names_ends() {
    let mut app = start(None);
    engine(&mut app, "holds the message without a word");
    tell(&mut app, "undo");
    app.wait_for(WAITING).unwrap();
    app.run_for(LONG).unwrap();
    app.wait_for(NOT_UNDONE).unwrap();
    // The first try and six more.
    assert!(app.shows("Undos: 7"));
    app.run_for(LONG).unwrap();
    assert!(app.shows("Undos: 7"));
}

#[test]
fn a_move_that_failed_keeps_no_other_message_from_returning() {
    let mut app = start(None);
    engine(&mut app, "moves both messages");
    tell(&mut app, "undo both");
    app.wait_for(WAITING).unwrap();
    engine(&mut app, "loses the second move");
    app.run_for(LONG).unwrap();
    assert!(app.shows("Returned: none"));
    engine(&mut app, "has moved the message");
    app.wait_for("Returned: 42").unwrap();
    // Why the change failed was told first, and stays until it is dismissed.
    app.wait_for("Couldn’t sync a mail change").unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for(NOT_UNDONE).unwrap();
}

/// Device storage that is full.
struct Full;

impl StorageBackend for Full {
    fn load(&self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }

    fn write(&self, _: StorageChange) -> Result<(), String> {
        Err("full".to_owned())
    }
}

#[test]
fn favorites_that_cannot_be_saved_are_reported_once() {
    let mut app = start(Some(Arc::new(Full)));
    assert!(!app.shows(NOT_SAVED));
    tell(&mut app, "favorite");
    app.wait_for(NOT_SAVED).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, LONG).unwrap();
    tell(&mut app, "favorite");
    app.settle();
    assert!(!app.shows(NOT_SAVED));
}
