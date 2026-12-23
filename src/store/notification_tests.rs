//! Headless regression coverage over the workbench and its real window notifications.

use std::{
    cell::RefCell,
    future::ready,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    FlagChange, GmailSettings, MailboxId, MessageSummary, OutboxKind, ServerSettings, ThreadId,
};
use nsh_core::{
    element::desktop::{current_window, window as app_window},
    platform::{Idiom, Languages, Locale, Os},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::{DragOptions, Headless};

use super::*;
use crate::{backend::Backend, nav::Nav, pages, ui};

const ACCOUNT: AccountId = AccountId::new(1);
const QUOTA_DETAIL: &str = "The mail server is limiting requests. Wait before trying again.";
const BATCH_DETAIL: &str = "FluxMail couldn’t finish this right now: invalid Gmail batch response.";
const DISMISS: &str = "role:button[Dismiss notification]";
const WINDOW_GONE: Duration = Duration::from_secs(2);

// Fail the next catalog request without disconnecting the event stream. This
// isolates a metadata read failure from a backend or account teardown.
thread_local! {
    static CATALOG_OFFLINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LEASE_STATUS: std::cell::Cell<Option<Signal<&'static str>>> = const { std::cell::Cell::new(None) };
}

fn catalog_page() -> Response {
    use fluxmail_proto::{Attachment, AttachmentGroup, AttachmentMatch, AttachmentResults, PartId};

    let message = serde_json::from_value(serde_json::json!({
        "id": 42, "account": ACCOUNT, "mailbox": 1, "thread": 42,
        "subject": "Draft budget", "to": [], "cc": [], "date": 1,
        "flags": fluxmail_proto::MessageFlags::default(), "keywords": [], "size": 42
    }))
    .unwrap();
    let part = PartId("2".into());
    let attachment = Attachment {
        part: part.clone(),
        name: Some("budget.csv".into()),
        mime_type: "text/csv".into(),
        size: 20,
        content_id: None,
        inline: false,
        location: Default::default(),
    };
    Response::AttachmentResults(AttachmentResults {
        groups: vec![AttachmentMatch {
            generation: 1,
            group: AttachmentGroup {
                message,
                attachments: vec![attachment],
            },
            matched: vec![part],
            retained: Vec::new(),
            sent: false,
        }],
        total: 1,
        ..Default::default()
    })
}

struct ScriptedBackend {
    events: Receiver<Event>,
    sender: Sender<Event>,
    operation: std::cell::Cell<u64>,
    waiting: RefCell<Option<Sender<()>>>,
    inbox: Option<RefCell<Vec<MessageSummary>>>,
}

impl Backend for ScriptedBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        if let Query::BeginAttachmentStage { .. } = query {
            return Box::pin(async {
                LEASE_STATUS.get().unwrap().set("Beginning copy");
                timer(Duration::from_secs(2)).await;
                Ok(Response::BeginAttachmentStage("copy-1".into()))
            });
        }
        if let Query::AppendAttachmentStage { .. } = query {
            return Box::pin(async {
                LEASE_STATUS.get().unwrap().set("Appending copy");
                timer(Duration::from_secs(2)).await;
                Ok(Response::AppendAttachmentStage)
            });
        }
        if let Query::FinishAttachmentStage { .. } = query {
            return Box::pin(async {
                LEASE_STATUS.get().unwrap().set("Sealing copy");
                std::future::pending().await
            });
        }
        if let Query::StageAttachment { .. } = query {
            return Box::pin(async {
                LEASE_STATUS.get().unwrap().set("Copying attachment");
                timer(Duration::from_secs(2)).await;
                Ok(Response::StageAttachment("copy-1".into()))
            });
        }
        if let Query::SetAttachmentRetained {
            operation,
            retained,
            source,
        } = &query
        {
            assert!(*retained);
            assert_eq!(source.message, MessageId::new(42));
            assert_eq!(source.generation, 1);
            assert_eq!(source.part.0, "2");
            if *operation == 1 {
                return Box::pin(ready(Ok(Response::AttachmentStorageFull)));
            }
            let (tx, rx) = async_channel::bounded(1);
            self.waiting.replace(Some(tx));
            return Box::pin(async move {
                rx.recv().await.unwrap();
                Ok(Response::AttachmentRetentionCanceled)
            });
        }
        if let Query::ReaderBody {
            id,
            local_only: false,
        } = query
        {
            return Box::pin(async move {
                let code = match id.get() {
                    42 => Some("010196"),
                    43 => None,
                    44 => {
                        timer(Duration::from_millis(500)).await;
                        Some("991122")
                    }
                    _ => panic!("unexpected body {id}"),
                };
                let body = serde_json::from_value(serde_json::json!({
                    "id": id, "cc": [], "bcc": [], "reply_to": [], "attachments": [],
                    "verification_code": code.map(|code| serde_json::json!({"code": code}))
                }))
                .unwrap();
                Ok(Response::ReaderBody(Some(body)))
            });
        }
        Box::pin(ready(Ok(match query {
            Query::RefreshAttachmentIndex { .. } | Query::AttachmentResults { .. }
                if CATALOG_OFFLINE.get() =>
            {
                return Box::pin(ready(Err(Failure::new(
                    FailureKind::Unavailable,
                    "offline",
                ))));
            }
            Query::RefreshAttachmentIndex { .. } => {
                Response::RefreshAttachmentIndex(Default::default())
            }
            Query::AttachmentResults { .. } => catalog_page(),
            Query::BeginAttachmentRetention => {
                let next = self.operation.get() + 1;
                self.operation.set(next);
                Response::BeginAttachmentRetention(next)
            }
            Query::Accounts => Response::Accounts(vec![Account {
                id: ACCOUNT,
                display_name: "Example".to_owned(),
                address: EmailAddress::parse("reader@example.org").unwrap(),
                settings: Some(ServerSettings::Gmail(GmailSettings::default())),
                sync_interval_secs: None,
            }]),
            Query::Mailboxes => Response::Mailboxes(Vec::new()),
            Query::SyncStates => Response::SyncStates(vec![AccountSync {
                account: ACCOUNT,
                state: SyncState::Syncing,
                retry_at: None,
            }]),
            Query::Outbox => Response::Outbox(Vec::new()),
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::Identities => Response::Identities(
                serde_json::from_value(serde_json::json!([{
                    "id": 1, "account": ACCOUNT, "name": "", "address": "reader@example.org",
                    "reply_to": null, "signature": "", "is_default": true
                }]))
                .unwrap(),
            ),
            Query::QuotedDraft { request } => Response::QuotedDraft(
                serde_json::from_value(serde_json::json!({
                    "compose": request.compose, "account": ACCOUNT, "identity": 1,
                    "to": [], "cc": [], "bcc": [], "subject": "Re: First message",
                    "text": null, "html": null, "attachments": [], "reply_of": request.message,
                    "forward_of": null, "request_receipt": false, "protection": null
                }))
                .unwrap(),
            ),
            // Nothing is pinned.
            Query::ScopePage(_) => Response::ScopePage(fluxmail_proto::ScopePage {
                messages: Vec::new(),
                next: None,
                counts: None,
            }),
            Query::Messages { .. } => Response::Messages(
                self.inbox
                    .as_ref()
                    .map(|rows| rows.borrow().clone())
                    .unwrap_or_default(),
            ),
            // As a backend that cannot tell answers. NSH would catch a panic
            // here, and tests in the same process that watch for one count it.
            _ => {
                return Box::pin(ready(Err(Failure::new(
                    FailureKind::Unavailable,
                    "not scripted",
                ))));
            }
        })))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if let Command::CancelAttachmentRetention { operation } = command {
            if operation == 2
                && let Some(tx) = self.waiting.take()
            {
                tx.try_send(()).unwrap();
            }
            return Box::pin(ready(Ok(())));
        }
        if let Command::ReleaseStagedAttachment { token } = command {
            assert_eq!(token, "copy-1");
            LEASE_STATUS.get().unwrap().set("Copy released");
            return Box::pin(ready(Ok(())));
        }
        if let Command::SetFlags { messages, change } = command {
            assert_eq!(messages, [MessageId::new(42)]);
            assert_eq!(
                change,
                FlagChange {
                    seen: Some(true),
                    ..FlagChange::default()
                }
            );
            return Box::pin(async {
                timer(Duration::from_millis(400)).await;
                Err(Failure::new(FailureKind::Unavailable, "flag update failed"))
            });
        }
        if let Command::SendWithUndo { draft, .. } = command {
            self.sender
                .try_send(Event::OutboxChanged(vec![OutboxItem {
                    id: OutboxId::new(1),
                    compose: draft.compose,
                    account: ACCOUNT,
                    kind: OutboxKind::Send,
                    subject: draft.subject,
                    to: draft.to,
                    queued_at: 0,
                    state: OutboxState::Queued,
                    undo: None,
                    scheduled: None,
                    accepted: false,
                    undelivered: Vec::new(),
                }]))
                .unwrap();
            return Box::pin(ready(Ok(())));
        }
        if let Command::Authorize {
            account, provider, ..
        } = command
        {
            assert_eq!(account, ACCOUNT);
            assert_eq!(provider, fluxmail_proto::OAuthProvider::Google);
            return Box::pin(async {
                timer(Duration::from_millis(300)).await;
                Err(Failure::new(
                    FailureKind::Unauthenticated,
                    "sign-in declined",
                ))
            });
        }
        // A declined sign-in is ended in the engine as well.
        if let Command::CancelAuthorization { account } = command {
            assert_eq!(account, ACCOUNT);
            return Box::pin(ready(Ok(())));
        }
        assert!(matches!(command, Command::Sync { .. }));
        if let Some(inbox) = &self.inbox {
            assert!(matches!(command, Command::Sync { account: None }));
            let mut rows = inbox.borrow_mut();
            let id = i64::try_from(rows.len()).unwrap() + 1;
            let row = MessageSummary {
                id: MessageId::new(id),
                tags: Vec::new(),
                account: ACCOUNT,
                mailbox: MailboxId::new(1),
                thread: ThreadId::new(id),
                subject: format!("Delivery {id}"),
                from: None,
                to: Vec::new(),
                cc: Vec::new(),
                date: id,
                flags: Default::default(),
                keywords: Vec::new(),
                size: 0,
                has_attachments: None,
                preview: None,
                snoozed_until: None,
                pinned: false,
                set_aside: false,
                muted: false,
                screening: fluxmail_proto::Screening::Clear,
                focused: None,
                priority: None,
                sensitivity: None,
                list_id: None,
                unsubscribe_hint: None,
                follow_up: None,
            };
            rows.insert(0, row.clone());
            self.sender
                .try_send(Event::MessagesUpserted(vec![row]))
                .unwrap();
            return Box::pin(ready(Ok(())));
        }
        Box::pin(async {
            timer(Duration::from_millis(300)).await;
            Err(Failure::new(
                FailureKind::Unavailable,
                "the sync request was refused",
            ))
        })
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

fn open(inbox: Option<RefCell<Vec<MessageSummary>>>) -> BoxFuture<Result<SharedBackend, Failure>> {
    CATALOG_OFFLINE.set(false);
    let (sender, events) = async_channel::unbounded();
    let backend: SharedBackend = Rc::new(ScriptedBackend {
        events,
        sender,
        inbox,
        operation: std::cell::Cell::new(0),
        waiting: RefCell::default(),
    });
    Box::pin(ready(Ok(backend)))
}

#[component]
fn Fixture() -> impl IntoElement {
    workbench(Store::start(|| open(None)))
}

#[component]
fn LeaseFixture() -> impl IntoElement {
    let store = Store::start(|| open(None));
    let status = signal("Waiting for backend");
    LEASE_STATUS.set(Some(status));
    cleanup(|| LEASE_STATUS.set(None));
    let editor = signal(true);
    let copy = stored(None);
    on_host_event("close-editor", move |_| editor.set(false));
    on_host_event("release-handoff", move |_| {
        copy.replace(None);
    });
    view().child(text(move || status.get())).child(when(
        move || editor.get() && store.has_accounts(),
        move || {
            let local = stored(None);
            spawn(async move {
                let file = store.stage_attachment(vec![1], None).await.unwrap();
                copy.replace(Some(file.clone()));
                local.replace(Some(file));
                status.set("Attachment ready");
            });
            text("Editor open")
        },
    ))
}

#[test]
fn closing_an_editor_releases_even_a_late_copy_but_preserves_a_handoff() -> Result<(), String> {
    for close_early in [true, false] {
        let mut app = Headless::start(fixture_config(Root::of::<LeaseFixture>())).unwrap();
        app.wait_for("Copying attachment")?;
        if !close_early {
            app.run_for(Duration::from_secs(3))?;
            app.wait_for("Attachment ready")?;
        }
        app.send_host_event("close-editor", nsh_core::JsonValue::Null)?;
        app.run_for(Duration::from_secs(3))?;
        if app.shows("Editor open") {
            return Err("Editor remained mounted".into());
        }
        if !close_early {
            if !app.shows("Attachment ready") {
                return Err("Closing the editor released a file still owned by the handoff".into());
            }
            app.send_host_event("release-handoff", nsh_core::JsonValue::Null)?;
        }
        app.wait_for("Copy released")?;
    }
    Ok(())
}

#[component]
fn PendingLeaseFixture() -> impl IntoElement {
    let store = Store::start(|| open(None));
    let status = signal("Waiting for backend");
    LEASE_STATUS.set(Some(status));
    cleanup(|| LEASE_STATUS.set(None));
    let editor = signal(true);
    on_host_event("close-editor", move |_| editor.set(false));
    view().child(text(move || status.get())).child(when(
        move || editor.get() && store.has_accounts(),
        move || {
            spawn(async move {
                let mut stage = store.begin_attachment_stage(1).await.unwrap();
                stage.append(0, vec![1]).await.unwrap();
                drop(stage.finish().await);
            });
            text("Editor open")
        },
    ))
}

#[test]
fn cancellation_releases_a_pending_copy_at_each_protocol_boundary() {
    for phase in ["Beginning copy", "Appending copy", "Sealing copy"] {
        let mut app = Headless::start(fixture_config(Root::of::<PendingLeaseFixture>())).unwrap();
        app.wait_for(phase).unwrap();
        app.send_host_event("close-editor", nsh_core::JsonValue::Null)
            .unwrap();
        app.wait_for("Copy released").unwrap();
    }
}

#[component]
fn PullFixture() -> impl IntoElement {
    workbench(Store::start(|| open(Some(RefCell::default()))))
}

fn workbench(store: Store) -> impl IntoElement {
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);
    let residency = Residency::start(store, prefs, nav);
    provide_context(residency);
    let alerts = MailAlerts::start(store, prefs, nav);
    // Headless can't target the overlay by selector while the root is hidden.
    on_host_event("open-island-message", move |_| {
        alerts.open_current_message()
    });
    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .on_close_press(move |reason| residency.close_main_window(reason))
        .content(move || {
            residency.bind_main_window(current_window());
            fixture_content(store, alerts)
        })
}

fn fixture_content(store: Store, alerts: MailAlerts) -> impl IntoElement {
    let rate_count = stored(0_i64);
    let state = move |state, retry_at| {
        store.apply(Event::SyncStateChanged(AccountSync {
            account: ACCOUNT,
            state,
            retry_at,
        }))
    };
    on_host_event("saved-search-change", move |_| {
        // The scripted backend lives on the engine thread, not the test driver.
        CATALOG_OFFLINE.set(true);
        store.apply(Event::SavedSearchesChanged(Vec::new()));
    });
    on_host_event("remove-attachment-message", move |_| {
        store.apply(Event::MessagesRemoved {
            ids: vec![MessageId::new(42)],
        });
        store.apply(Event::AttachmentIndexChanged);
    });
    on_host_event("expire-grant", move |_| {
        state(
            SyncState::Failed(Failure::new(FailureKind::Unauthenticated, "invalid_grant")),
            None,
        );
    });
    on_host_event("reply-sent", move |_| {
        store.apply(Event::MessageSent {
            id: OutboxId::new(1),
            account: ACCOUNT,
        });
    });
    let fail_reply = move |kind| {
        let mut items = store.outbox.get_untracked();
        for item in &mut items {
            item.state = OutboxState::Failed(Failure::new(kind, "delivery failed"));
        }
        store.apply(Event::OutboxChanged(items));
    };
    on_host_event("reply-failed", move |_| {
        fail_reply(FailureKind::Unauthenticated)
    });
    on_host_event("reply-unfiled", move |_| {
        let mut items = store.outbox.get_untracked();
        for item in &mut items {
            item.accepted = true;
            item.state = OutboxState::Failed(Failure::new(FailureKind::Conflict, "no such folder"));
        }
        store.apply(Event::OutboxChanged(items));
    });
    on_host_event("reply-offline", move |_| {
        fail_reply(FailureKind::Unavailable)
    });
    on_host_event("island-code", move |value| {
        let id = value.as_i64().unwrap();
        alerts.present_alert(IncomingMailAlert {
            message_id: Some(MessageId::new(id)),
            subject: format!("Message {id}").into(),
            ..IncomingMailAlert::preview_sample()
        });
    });
    let modal = signal(false);
    view()
        .flex_1()
        .child(
            view().flex_row().children([
                ui::button(ui::Variant::Outline, "Limit sync").on_press(move || {
                    let count = rate_count.with(|count| {
                        *count += 1;
                        *count
                    });
                    state(
                        SyncState::Failed(Failure::new(
                            FailureKind::RateLimited,
                            format!("quota retry {count}"),
                        )),
                        Some(count),
                    );
                }),
                ui::button(ui::Variant::Outline, "Fail sync").on_press(move || {
                    state(
                        SyncState::Failed(Failure::new(
                            FailureKind::Unavailable,
                            "invalid Gmail batch response",
                        )),
                        None,
                    );
                }),
                ui::button(ui::Variant::Outline, "Start sync")
                    .on_press(move || state(SyncState::Syncing, None)),
                ui::button(ui::Variant::Outline, "Finish sync")
                    .on_press(move || state(SyncState::Idle, None)),
                ui::button(ui::Variant::Outline, "Show dialog").on_press(move || modal.set(true)),
            ]),
        )
        .child(
            ui::button(ui::Variant::Outline, "Incoming mail").on_press(move || {
                alerts.present_alert(IncomingMailAlert {
                    message_id: Some(MessageId::new(42)),
                    subject: "First message".into(),
                    ..IncomingMailAlert::preview_sample()
                });
                alerts.expand();
                alerts.reply_draft().set("Unsent reply".into());
                alerts.present_alert(IncomingMailAlert {
                    message_id: Some(MessageId::new(43)),
                    subject: "Queued message".into(),
                    ..IncomingMailAlert::preview_sample()
                });
            }),
        )
        .child(ui::macos_dynamic_island_window(alerts))
        .child(when(
            move || store.load() == Load::Ready,
            pages::workbench_surface,
        ))
        .child(when(modal, move || {
            ui::modal(
                || "Test dialog".to_owned(),
                ui::DIALOG_WIDTH,
                ui::ModalPlacement::Center,
                move || modal.set(false),
                ui::dialog_header(|| "Test dialog".to_owned(), move || modal.set(false)),
            )
        }))
        .child(ui::notification_layer(store.notifications(), None))
}

fn start() -> Headless {
    let mut config = fixture_config(Root::of::<Fixture>());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn fixture_config(root: Root) -> EngineConfig {
    EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(root.translations(crate::i18n::translations()))
    }
}

#[test]
fn pulling_to_refresh_shows_new_mail_only_after_a_full_pull_while_idle() {
    let mut config = fixture_config(Root::of::<PullFixture>());
    config.environment.os = Os::Android;
    let mut app = Headless::start(config).unwrap();
    let pull = |app: &mut Headless, label, distance| {
        app.drag(label, point(px(0.0), px(distance)), DragOptions::default())?;
        app.run_for(Duration::from_millis(400))
    };
    app.wait_for("Checking the mail server…").unwrap();
    pull(&mut app, "Checking the mail server…", 300.0).unwrap();
    assert!(!app.shows("Delivery 1"));
    app.press("Finish sync").unwrap();
    app.wait_for("No messages").unwrap();
    pull(&mut app, "No messages", 30.0).unwrap();
    assert!(app.shows("No messages"));
    pull(&mut app, "No messages", 300.0).unwrap();
    app.wait_for("Delivery 1").unwrap();
    pull(&mut app, "Delivery 1", 300.0).unwrap();
    app.wait_for("Delivery 2").unwrap();
    let first = app.screen().layout("Delivery 1").unwrap().unwrap();
    let latest = app.screen().layout("Delivery 2").unwrap().unwrap();
    assert!(latest.bounds.top() < first.bounds.top());
    assert!(!app.shows("Delivery 3"));
}

#[test]
fn attachment_retention_retries_after_disk_full_and_cancels_in_flight() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("budget.csv")?;
    app.press("id:attachment-select-file")?;
    app.press("id:attachment-retain-selected")?;
    app.wait_for("Not enough space on this device. Free up space and try again.")?;
    app.press("id:attachment-retention-retry")?;
    app.wait_for("Updating offline access…")?;
    app.run_for(Duration::from_millis(200))?;
    app.press("id:attachment-retention-cancel")?;
    app.wait_for_gone("id:attachment-retention", WINDOW_GONE)?;
    app.wait_for("Completed 0 of 1 attachments")?;
    if !app.screen().matches("id:attachment-retain-selected")? {
        return Err("Canceled retention showed a file as pinned or lost its selection".into());
    }
    Ok(())
}

#[test]
fn attachment_center_discards_deleted_rows_even_when_the_next_query_fails() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("budget.csv")?;
    app.wait_for("Synced mail · Excludes junk, trash and snoozed messages")?;
    app.send_host_event("saved-search-change", nsh_core::JsonValue::Null)?;
    app.run_for(Duration::from_millis(400))?;
    if !app.shows("budget.csv") || app.shows("Couldn’t finish loading attachments") {
        return Err("Changing saved searches reloaded the attachment catalog".into());
    }
    app.send_host_event("remove-attachment-message", nsh_core::JsonValue::Null)?;
    app.wait_for("Couldn’t finish loading attachments")?;
    if app.shows("budget.csv") {
        return Err("A deleted attachment survived a failed refresh".into());
    }
    Ok(())
}

#[test]
fn opening_mail_from_the_island_restores_the_hidden_main_window() {
    let mut app = start();
    app.wait_for("Checking the mail server…").unwrap();
    app.press("Incoming mail").unwrap();
    app.wait_for("First message").unwrap();
    app.press_window_close("main").unwrap();
    assert!(!app.window_state("main").unwrap().unwrap().visible);
    app.send_host_event("open-island-message", nsh_core::JsonValue::Null)
        .unwrap();
    assert!(app.window_state("main").unwrap().unwrap().visible);
}

#[test]
fn island_copies_the_visible_code_and_ignores_late_results() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("island-code", 44.into())?;
    app.wait_for("Message 44")?;
    app.send_host_event("island-code", 42.into())?;
    app.wait_for("Message 42")?;
    app.wait_for("role:button[Copy verification code]")?;
    app.run_for(Duration::from_millis(600))?;
    app.press("role:button[Copy verification code]")?;
    app.wait_for("role:button[Copied]")?;
    if app.screen().clipboard() != Some("010196") {
        return Err("The clipboard did not contain the current notification's code".into());
    }
    app.wait_for("Message 42")?;
    app.send_host_event("island-code", 43.into())?;
    app.wait_for("Message 43")?;
    if app
        .screen()
        .matches("id:dynamic-island-copy-verification-code")?
    {
        return Err("The next notification inherited the copy action".into());
    }
    Ok(())
}

#[test]
fn island_copy_keeps_draft_and_clears_action_on_queue_advance() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Incoming mail")?;
    app.wait_for("role:button[Copy verification code]")?;
    app.press("id:dynamic-island-copy-verification-code")?;
    app.wait_for("role:button[Copied]")?;
    if app.screen().clipboard() != Some("010196") {
        return Err("The clipboard did not contain the current notification's code".into());
    }
    if app.screen().input_text("id:dynamic-island-input")? != Some("Unsent reply") {
        return Err("Copying a code changed the quick reply draft".into());
    }
    app.press("id:dynamic-island-dismiss")?;
    app.wait_for("Queued message")?;
    if app
        .screen()
        .matches("id:dynamic-island-copy-verification-code")?
    {
        return Err("The next notification inherited the copy action".into());
    }
    Ok(())
}

/// A quick reply sent from the island, just after its undo window.
fn released_reply() -> Result<Headless, String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Incoming mail")?;
    app.wait_for("First message")?;
    app.press("id:dynamic-island-send")?;
    app.wait_for("id:dynamic-island-undo")?;
    app.run_for(Duration::from_millis(4200))?;
    app.wait_for_gone("id:dynamic-island-undo", WINDOW_GONE)?;
    if !app.screen().matches("id:dynamic-island-sending")? {
        return Err("A reply no server confirmed looked finished".into());
    }
    Ok(app)
}

#[test]
fn island_calls_a_reply_sent_only_once_it_was_delivered() -> Result<(), String> {
    let mut app = released_reply()?;
    app.send_host_event("reply-sent", nsh_core::JsonValue::Null)?;
    app.wait_for("Sent!")
}

#[test]
fn island_says_an_undelivered_reply_waits_in_the_outbox() -> Result<(), String> {
    let mut app = released_reply()?;
    app.run_for(Duration::from_millis(6200))?;
    app.wait_for("Waiting in the outbox")?;
    app.run_for(Duration::from_secs(4))?;
    app.wait_for("Queued message")
}

#[test]
fn island_says_an_offline_reply_waits_in_the_outbox() -> Result<(), String> {
    let mut app = released_reply()?;
    app.send_host_event("reply-offline", nsh_core::JsonValue::Null)?;
    app.wait_for("Waiting in the outbox")
}

#[test]
fn a_reply_the_server_took_is_called_sent_though_its_copy_was_not_saved() -> Result<(), String> {
    let mut app = released_reply()?;
    app.send_host_event("reply-unfiled", nsh_core::JsonValue::Null)?;
    app.wait_for("Sent!")?;
    app.wait_for("Sent, but the sent copy could not be saved")
}

#[test]
fn island_leaves_a_failed_reply_to_the_outbox() -> Result<(), String> {
    let mut app = released_reply()?;
    app.send_host_event("reply-failed", nsh_core::JsonValue::Null)?;
    app.wait_for("Needs attention in the outbox")?;
    if app.screen().matches("id:dynamic-island-input")? || app.screen().count(DISMISS)? != 1 {
        return Err("expected one notice and no second copy of the reply".into());
    }
    Ok(())
}

#[test]
fn island_read_failure_survives_retraction_without_affecting_the_next_message() -> Result<(), String>
{
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Incoming mail")?;
    app.wait_for("First message")?;
    app.press("role:button[Mark as read]")?;
    app.run_for(Duration::from_millis(300))?;
    app.wait_for("Queued message")?;
    app.run_for(Duration::from_millis(200))?;
    app.wait_for("Couldn’t update the message")?;
    app.press("id:dynamic-island-dismiss")?;
    app.run_for(Duration::from_millis(500))?;
    app.wait_for_gone("id:dynamic-island", WINDOW_GONE)?;
    app.wait_for("Checking the mail server…")
}

#[test]
fn expired_grant_can_be_repaired_from_notice_and_account_without_a_password_prompt() {
    let mut app = start();
    app.wait_for("Checking the mail server…").unwrap();
    app.send_host_event("expire-grant", nsh_core::JsonValue::Null)
        .unwrap();
    app.wait_for("Sign in again to let FluxMail sync this account.")
        .unwrap();
    assert!(!app.screen().shows("The account needs its password again."));
    app.press("role:button[Reauthorize]").unwrap();
    app.wait_for("Waiting for browser…").unwrap();
    app.run_for(Duration::from_millis(400)).unwrap();
    app.wait_for("Couldn’t reauthorize account").unwrap();
    app.press(DISMISS).unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("Sign-in required").unwrap();
    app.press("role:button[Reauthorize]").unwrap();
    app.run_for(Duration::from_millis(400)).unwrap();
    app.wait_for("Couldn’t reauthorize account").unwrap();
    app.press("Finish sync").unwrap();
    app.wait_for_gone(DISMISS, WINDOW_GONE).unwrap();
    app.wait_for("Up to date").unwrap();
}

#[test]
fn ordinary_oauth_sync_failure_offers_retry_and_browser_sign_in() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Fail sync")?;
    app.wait_for("role:button[Reauthorize]")?;
    app.press("role:button[Retry sync]")?;
    app.run_for(Duration::from_millis(400))?;
    app.wait_for("FluxMail couldn’t finish this right now: the sync request was refused.")
}

#[test]
fn repeated_rate_limit_waits_for_recovery_before_notifying_again() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    if app.screen().shows("No messages") {
        return Err("syncing mailbox appeared empty".into());
    }
    app.press("Limit sync")?;
    app.wait_for(QUOTA_DETAIL)?;
    app.wait_for("Mail sync is paused")?;
    if app.screen().shows("quota retry 1") || app.screen().count(DISMISS)? != 1 {
        return Err("expected one dismissible, localized quota notice".into());
    }
    app.press(DISMISS)?;
    app.wait_for_gone(QUOTA_DETAIL, WINDOW_GONE)?;
    app.press("Start sync")?;
    app.press("Limit sync")?;
    app.wait_for("Mail sync is paused")?;
    if app.screen().count(DISMISS)? != 0 {
        return Err("the same quota episode reopened a dismissed notice".into());
    }
    app.press("Finish sync")?;
    app.wait_for("No messages")?;
    app.press("Limit sync")?;
    app.wait_for(QUOTA_DETAIL)?;
    Ok(())
}

#[test]
fn a_command_failure_survives_navigation_and_waits_behind_the_previous_error() -> Result<(), String>
{
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.press("role:button[Sync mail]")?;
    app.press("Fail sync")?;
    app.wait_for(BATCH_DETAIL)?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Account info]")?;
    app.run_for(Duration::from_millis(400))?;
    app.press(DISMISS)?;
    app.wait_for("FluxMail couldn’t finish this right now: the sync request was refused.")?;
    app.set_viewport(Size::new(px(340.0), px(720.0)))?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)
}

#[test]
fn dialog_exposes_the_same_notice_in_the_current_language() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Limit sync")?;
    app.wait_for(QUOTA_DETAIL)?;
    app.press("Show dialog")?;
    app.wait_for("Test dialog")?;
    if app.screen().count(DISMISS)? != 1 {
        return Err("expected one dismissible notice in the dialog".into());
    }
    app.set_environment("setLocale(zh-Hans-CN)", |environment| {
        environment.locale = Locale::parse("zh-Hans-CN").unwrap();
        environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    })?;
    app.wait_for("邮件服务器暂时限制请求，请稍后再试。")?;
    app.press("role:button[关闭通知]")?;
    app.wait_for_gone("邮件服务器暂时限制请求，请稍后再试。", WINDOW_GONE)?;
    app.wait_for("Test dialog")?;
    app.press("role:button[关闭]")?;
    app.wait_for_gone("Test dialog", WINDOW_GONE)?;
    if app.screen().count("role:button[关闭通知]")? != 0 {
        return Err("dismissed dialog notice returned to the workbench".into());
    }
    Ok(())
}
