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
    platform::{Idiom, Languages, Locale, Os, TimeZone},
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
    static REFUSE_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ENCRYPTED_MAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Identities sign, and a switch can take the answered message away.
    static SIGNED_MAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ORIGINAL_GONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ALREADY_REPLIED:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};
    static OLDER_SENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SENT_ELSEWHERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn delivery(id: i64) -> MessageSummary {
    MessageSummary {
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
        returned_at: None,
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
    }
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
    failed_at_start: bool,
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
                let mut body: fluxmail_proto::MessageBody =
                    serde_json::from_value(serde_json::json!({
                        "id": id, "cc": [], "bcc": [], "reply_to": [], "attachments": [],
                        "verification_code": code.map(|code| serde_json::json!({"code": code}))
                    }))
                    .unwrap();
                body.security = ENCRYPTED_MAIL
                    .get()
                    .then_some(fluxmail_proto::MessageSecurity {
                        scheme: fluxmail_proto::CryptoScheme::OpenPgp,
                        encrypted: true,
                        decrypted: true,
                        signature: None,
                    });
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
                state: if self.failed_at_start {
                    SyncState::Failed(Failure::new(FailureKind::Unauthenticated, "invalid_grant"))
                } else {
                    SyncState::Syncing
                },
                retry_at: None,
            }]),
            Query::Outbox if self.failed_at_start => {
                Response::Outbox(vec![failed_send("no route")])
            }
            Query::Outbox => Response::Outbox(Vec::new()),
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::Identities if SIGNED_MAIL.get() => Response::Identities(
                serde_json::from_value(serde_json::json!([
                    {
                        "id": 1, "account": ACCOUNT, "name": "", "address": "reader@example.org",
                        "reply_to": null, "signature": "Ada Lovelace", "is_default": true
                    },
                    {
                        "id": 2, "account": ACCOUNT, "name": "", "address": "alias@example.org",
                        "reply_to": null, "signature": "Alias desk", "is_default": false
                    }
                ]))
                .unwrap(),
            ),
            Query::Identities => Response::Identities(
                serde_json::from_value(serde_json::json!([{
                    "id": 1, "account": ACCOUNT, "name": "", "address": "reader@example.org",
                    "reply_to": null, "signature": "", "is_default": true
                }]))
                .unwrap(),
            ),
            Query::ReplyActivity { source } => {
                Response::ReplyActivity(fluxmail_proto::ReplyActivity {
                    source,
                    parent: None,
                    account: ACCOUNT,
                    comparable: !OLDER_SENT.get(),
                    history_gap: OLDER_SENT
                        .get()
                        .then_some(fluxmail_proto::ReplyHistoryGap::OlderMessages),
                    sent_elsewhere: SENT_ELSEWHERE
                        .get()
                        .then(|| OutboxId::new(9))
                        .into_iter()
                        .collect(),
                    sent: Vec::new(),
                    queued: ALREADY_REPLIED
                        .get()
                        .then(|| OutboxId::new(5))
                        .into_iter()
                        .collect(),
                })
            }
            Query::QuotedDraft { request } => {
                let mut draft: fluxmail_proto::Draft = serde_json::from_value(serde_json::json!({
                    "compose": request.compose, "account": ACCOUNT, "identity": 1,
                    "to": [{"name": "Partner", "address": "reply@outside.example"}],
                    "cc": [], "bcc": [],
                    "subject": format!("Re: UTC{:+}", request.style.utc_offset_minutes),
                    "text": null, "html": null, "attachments": [], "reply_of": request.message,
                    "forward_of": null, "request_receipt": false, "protection": null
                }))
                .unwrap();
                // A signature above the quote.
                let unsigned = SIGNED_MAIL.get().then(|| {
                    draft.text = Some("\n\n-- \nAda Lovelace\n\n> The roof is open.".to_owned());
                    draft.html = Some(
                        "<p><br></p><div>-- <br>Ada Lovelace</div>\
                         <blockquote type=\"cite\">The roof is open.</blockquote>"
                            .to_owned(),
                    );
                    fluxmail_proto::QuotedBody {
                        text: "\n\n> The roof is open.".to_owned(),
                        html: "<p><br></p><blockquote type=\"cite\">The roof is open.</blockquote>"
                            .to_owned(),
                    }
                });
                Response::QuotedDraft { draft, unsigned }
            }
            Query::MessageSummary { .. } if ORIGINAL_GONE.get() => {
                return Box::pin(ready(Err(Failure::new(FailureKind::NotFound, "gone"))));
            }
            // What the composer asks before it quotes.
            Query::MessageSummary { id } if ENCRYPTED_MAIL.get() => {
                Response::MessageSummary(delivery(id.get()))
            }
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
        if let Command::SendReviewedReply {
            draft,
            reviewed,
            timing: fluxmail_proto::ReplyTiming::WithUndo { .. },
            ..
        } = command
        {
            assert!(reviewed.sent.is_empty() && reviewed.queued.is_empty());
            assert_eq!(
                draft.reply_of.map(fluxmail_proto::ReplySource::Original),
                Some(reviewed.source)
            );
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
                    partial: false,
                    meeting_notice: None,
                    invitation_reply: None,
                    undelivered: Vec::new(),
                }]))
                .unwrap();
            return Box::pin(ready(Ok(())));
        }
        // Taking the request is no confirmation: `reply-canceled` is.
        if let Command::CancelOutgoing { id } = command {
            assert_eq!(id, OutboxId::new(1));
            return Box::pin(ready(if REFUSE_CANCEL.get() {
                Err(Failure::new(
                    FailureKind::InvalidInput,
                    "the outbox entry is being worked on",
                ))
            } else {
                Ok(())
            }));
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
            let row = delivery(id);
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

fn failed_send(reason: &str) -> OutboxItem {
    OutboxItem {
        id: OutboxId::new(9),
        compose: fluxmail_proto::ComposeId(9),
        account: ACCOUNT,
        kind: OutboxKind::Send,
        subject: "From before".to_owned(),
        to: Vec::new(),
        queued_at: 0,
        state: OutboxState::Failed(Failure::new(FailureKind::Unavailable, reason)),
        undo: None,
        scheduled: None,
        accepted: false,
        partial: false,
        meeting_notice: None,
        invitation_reply: None,
        undelivered: Vec::new(),
    }
}

fn open(inbox: Option<RefCell<Vec<MessageSummary>>>) -> BoxFuture<Result<SharedBackend, Failure>> {
    scripted(inbox, false)
}

fn scripted(
    inbox: Option<RefCell<Vec<MessageSummary>>>,
    failed_at_start: bool,
) -> BoxFuture<Result<SharedBackend, Failure>> {
    CATALOG_OFFLINE.set(false);
    REFUSE_CANCEL.set(false);
    ENCRYPTED_MAIL.set(false);
    let (sender, events) = async_channel::unbounded();
    let backend: SharedBackend = Rc::new(ScriptedBackend {
        failed_at_start,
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
fn FailedAtStart() -> impl IntoElement {
    workbench(Store::start(|| scripted(None, true)))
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
    on_host_event("review-external-replies", move |_| {
        let before = store.recipient_policy(ACCOUNT).unwrap();
        store
            .set_organization_domains(ACCOUNT, &before, Domains::parse("example.org").unwrap())
            .unwrap();
    });
    on_host_event("submit-island-reply", move |_| alerts.submit_reply());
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
    on_host_event("keep-transferred", move |_| {
        store.apply(Event::TransferOriginalsKept {
            ids: vec![MessageId::new(42), MessageId::new(43)],
        });
    });
    on_host_event("server-alert", move |_| {
        store.apply(Event::ServerAlert {
            account: ACCOUNT,
            message: "Maintenance tonight".to_owned(),
        });
    });
    on_host_event("fail-command", move |title| {
        let title = match title.as_str().unwrap() {
            "send" => "compose.undo.failed",
            _ => "mail.move.undo_failed",
        };
        store.report(title, Message::NotReady);
    });
    on_host_event("reply-sent", move |_| {
        store.apply(Event::MessageSent {
            id: OutboxId::new(1),
            account: ACCOUNT,
        });
    });
    // One message is in the outbox and failed for this reason, or none is.
    on_host_event("outbox-failure", move |reason| {
        let failed = reason.as_str().map(failed_send);
        store.apply(Event::OutboxChanged(failed.into_iter().collect()));
    });
    on_host_event("refuse-cancel", move |_| REFUSE_CANCEL.set(true));
    on_host_event("encrypted-mail", move |_| ENCRYPTED_MAIL.set(true));
    on_host_event("signed-replies", move |_| SIGNED_MAIL.set(true));
    on_host_event("already-replied", move |_| ALREADY_REPLIED.set(true));
    on_host_event("older-sent", move |_| OLDER_SENT.set(true));
    on_host_event("sent-elsewhere", move |_| SENT_ELSEWHERE.set(true));
    on_host_event("switch-mailbox", move |_| {
        ORIGINAL_GONE.set(true);
        store.apply(Event::AccountUpdated(Account {
            id: ACCOUNT,
            display_name: "Example".to_owned(),
            address: EmailAddress::parse("moved@example.org").unwrap(),
            settings: Some(ServerSettings::Gmail(GmailSettings::default())),
            sync_interval_secs: None,
        }));
    });
    on_host_event("reply-canceled", move |_| {
        store.apply(Event::OutboxChanged(Vec::new()));
        store.apply(Event::OutgoingCanceled {
            id: OutboxId::new(1),
            account: ACCOUNT,
        });
    });
    on_host_event("remove-message", move |value| {
        store.apply(Event::MessagesRemoved {
            ids: vec![MessageId::new(value.as_i64().unwrap())],
        });
    });
    on_host_event("island-unsigned", move |_| {
        alerts.present_alert(IncomingMailAlert::from_summary(&delivery(43), false));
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
    // The server's answer to the cancel got lost; the engine asks again.
    on_host_event("cancel-unanswered", move |_| {
        let mut items = store.outbox.get_untracked();
        for item in &mut items {
            item.undo = Some(fluxmail_proto::SendUndo {
                until: 0,
                on_server: true,
                cancellation_requested: true,
            });
            item.state = OutboxState::Failed(Failure::new(FailureKind::Unavailable, "timed out"));
        }
        store.apply(Event::OutboxChanged(items));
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
                    date: Some(0),
                    ..IncomingMailAlert::preview_sample()
                });
                alerts.expand();
                alerts.reply_draft().set("Unsent reply".into());
                alerts.present_alert(IncomingMailAlert {
                    message_id: Some(MessageId::new(43)),
                    subject: "Queued message".into(),
                    date: Some(0),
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
    start_in("UTC")
}

fn start_in(zone: &str) -> Headless {
    let mut config = fixture_config(Root::of::<Fixture>());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.environment.locale_settings.time_zone = TimeZone::parse(zone).unwrap();
    Headless::start(config).unwrap()
}

fn fixture_config(root: Root) -> EngineConfig {
    EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(crate::configure_root(root))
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
    app.wait_for("Keeping offline: 0 of 1")?;
    app.run_for(Duration::from_millis(200))?;
    app.press("id:attachment-retention-cancel")?;
    app.wait_for("Completed 0 of 1 attachments")?;
    app.wait_for_gone("id:attachment-retention-cancel", WINDOW_GONE)?;
    if !app.screen().matches("id:attachment-retain-selected")? {
        return Err("Canceled retention showed a file as pinned or lost its selection".into());
    }
    Ok(())
}

#[test]
fn a_failed_retention_gives_way_to_the_next_without_being_dismissed() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("budget.csv")?;
    app.press("id:attachment-select-file")?;
    app.press("id:attachment-retain-selected")?;
    app.wait_for("Not enough space on this device. Free up space and try again.")?;
    app.press("id:attachment-retain-selected")?;
    app.wait_for("Keeping offline: 0 of 1")?;
    app.wait_for_gone("id:attachment-retention-retry", WINDOW_GONE)
}

#[test]
fn attachment_center_discards_deleted_rows_even_when_the_next_query_fails() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("budget.csv")?;
    app.wait_for("Synced mail · Excludes spam, trash and snoozed messages")?;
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
    discard_draft(&mut app)?;
    app.wait_for("Queued message")?;
    if app
        .screen()
        .matches("id:dynamic-island-copy-verification-code")?
    {
        return Err("The next notification inherited the copy action".into());
    }
    Ok(())
}

const REPLY: &str = "id:dynamic-island-input";
const DISCARD_HINT: &str = "Close again to discard your reply";

/// Closes the island over a typed reply, which takes two presses.
fn discard_draft(app: &mut Headless) -> Result<(), String> {
    app.press("id:dynamic-island-dismiss")?;
    app.wait_for(DISCARD_HINT)?;
    app.press("id:dynamic-island-dismiss")
}

/// The island with a typed reply to "First message" and another alert queued.
fn typed_reply() -> Result<Headless, String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Incoming mail")?;
    app.wait_for(REPLY)?;
    Ok(app)
}

#[track_caller]
fn expect_reply(app: &Headless, text: &str) -> Result<(), String> {
    match app.screen().input_text(REPLY)? {
        Some(shown) if shown == text => Ok(()),
        shown => Err(format!(
            "line {}: the reply field holds {shown:?}, not {text:?}; on screen: {:?}",
            std::panic::Location::caller().line(),
            app.screen().texts()
        )),
    }
}

fn expect_no_input(app: &Headless) -> Result<(), String> {
    if app.screen().matches(REPLY)? {
        return Err("the text of a reply that goes out was offered again".into());
    }
    Ok(())
}

/// A quick reply whose Undo was just pressed.
fn undone_reply(refused: bool) -> Result<Headless, String> {
    let mut app = typed_reply()?;
    app.press("Finish sync")?;
    if refused {
        app.send_host_event("refuse-cancel", nsh_core::JsonValue::Null)?;
    }
    app.press("id:dynamic-island-send")?;
    app.wait_for("id:dynamic-island-undo")?;
    app.press("id:dynamic-island-undo")?;
    Ok(app)
}

#[test]
fn an_external_quick_reply_moves_the_actual_recipient_and_unsent_text_to_the_composer()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut config = fixture_config(Root::of::<Fixture>());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.data_dir = Some(directory.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.send_host_event("review-external-replies", nsh_core::JsonValue::Null)?;
    app.press("Incoming mail")?;
    app.wait_for(REPLY)?;
    app.press_window_close("main")?;
    app.send_host_event("submit-island-reply", nsh_core::JsonValue::Null)?;
    app.wait_for("label:Subject")?;
    app.wait_for("External · Partner")?;
    app.wait_for("text:/^1 outside your organization/")?;
    app.wait_for("Unsent reply")?;
    if !app
        .window_state("main")?
        .is_some_and(|window| window.visible)
    {
        return Err("expected the main window to reopen for review".into());
    }
    if app.screen().matches("id:dynamic-island-undo")? || app.screen().matches("Sent!")? {
        return Err("the external reply should still be unsent".into());
    }
    Ok(())
}

#[test]
fn a_quick_reply_moved_to_the_composer_loses_its_signature_with_its_sender() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut config = fixture_config(Root::of::<Fixture>());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.data_dir = Some(directory.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.send_host_event("review-external-replies", nsh_core::JsonValue::Null)?;
    app.send_host_event("signed-replies", nsh_core::JsonValue::Null)?;
    app.press("Incoming mail")?;
    app.wait_for(REPLY)?;
    app.press_window_close("main")?;
    app.send_host_event("submit-island-reply", nsh_core::JsonValue::Null)?;
    app.wait_for("label:Subject")?;
    app.send_host_event("switch-mailbox", nsh_core::JsonValue::Null)?;
    app.wait_for("text:/The sending mailbox changed/")?;
    app.answer_dialogs_myself();
    app.press("label:Choose sending account")?;
    app.wait_for("role:menuitemradio[alias@example.org]")?;
    app.press("role:menuitemradio[alias@example.org]")?;
    app.wait_until("review the mailbox", Duration::from_secs(5), |screen| {
        !screen.dialogs().is_empty()
    })?;
    app.answer_dialog(nsh_testing::DialogAnswer::Press(
        "Use this mailbox".to_owned(),
    ))?;
    app.wait_for_gone("text:/The sending mailbox changed/", Duration::from_secs(5))?;
    app.press("role:button[Show quoted message]")?;
    app.wait_for("text:/The roof is open/")?;
    if app.screen().matches("text:/Ada Lovelace/")? {
        return Err("the last sender's signature is still in the quote".into());
    }
    Ok(())
}

#[test]
fn an_undo_that_comes_too_late_says_so_and_does_not_offer_the_text_again() -> Result<(), String> {
    let mut app = undone_reply(true)?;
    app.wait_for("Couldn’t undo the reply")?;
    expect_no_input(&app)?;
    if app.screen().count(DISMISS)? != 1 || app.screen().matches("id:dynamic-island-undo")? {
        return Err("expected one notice and no second Undo".into());
    }
    app.send_host_event("reply-sent", nsh_core::JsonValue::Null)?;
    app.wait_for("Sent!")
}

#[test]
fn a_reply_sent_in_spite_of_undo_is_called_sent() -> Result<(), String> {
    let mut app = undone_reply(false)?;
    app.wait_for("Undoing…")?;
    expect_no_input(&app)?;
    app.send_host_event("reply-sent", nsh_core::JsonValue::Null)?;
    app.wait_for("Sent!")?;
    expect_no_input(&app)
}

#[test]
fn a_confirmed_undo_returns_the_text() -> Result<(), String> {
    let mut app = undone_reply(false)?;
    app.wait_for("Undoing…")?;
    app.send_host_event("reply-canceled", nsh_core::JsonValue::Null)?;
    app.wait_for(REPLY)?;
    expect_reply(&app, "Unsent reply")
}

#[test]
fn an_undo_nobody_answers_points_to_the_outbox() -> Result<(), String> {
    let mut app = undone_reply(false)?;
    app.wait_for("Undoing…")?;
    app.run_for(Duration::from_secs(30))?;
    app.wait_for("Couldn’t undo. Check the outbox.")?;
    expect_no_input(&app)?;
    // The confirmation deletes the entry, so the text must come back.
    app.send_host_event("reply-canceled", nsh_core::JsonValue::Null)?;
    app.wait_for(REPLY)?;
    expect_reply(&app, "Unsent reply")
}

#[test]
fn an_undo_confirmed_after_the_island_moved_on_returns_the_text() -> Result<(), String> {
    let mut app = undone_reply(false)?;
    app.wait_for("Undoing…")?;
    app.run_for(Duration::from_secs(34))?;
    app.wait_for("Queued message")?;
    app.send_host_event("reply-canceled", nsh_core::JsonValue::Null)?;
    // The alert on show has its time first.
    expect_no_input(&app)?;
    app.run_for(Duration::from_secs(7))?;
    app.wait_for(REPLY)?;
    app.wait_for("First message")?;
    expect_reply(&app, "Unsent reply")
}

#[test]
fn an_undo_whose_answer_got_lost_waits_for_the_next_one() -> Result<(), String> {
    let mut app = undone_reply(false)?;
    app.wait_for("Undoing…")?;
    app.send_host_event("cancel-unanswered", nsh_core::JsonValue::Null)?;
    app.wait_for("Undoing…")?;
    expect_no_input(&app)?;
    app.send_host_event("reply-canceled", nsh_core::JsonValue::Null)?;
    app.wait_for(REPLY)?;
    expect_reply(&app, "Unsent reply")
}

#[test]
fn new_mail_waits_while_the_island_is_hovered() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("island-code", 43.into())?;
    app.wait_for("Message 43")?;
    app.hover("id:dynamic-island-header")?;
    app.send_host_event("island-code", 42.into())?;
    app.run_for(Duration::from_secs(10))?;
    if !app.shows("Message 43") || app.shows("Message 42") {
        return Err("new mail took the place of the alert under the pointer".into());
    }
    app.hover("role:button[Limit sync]")?;
    app.run_for(Duration::from_secs(6))?;
    app.wait_for("Message 42")
}

#[test]
fn new_mail_waits_while_an_empty_reply_is_open() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("island-code", 43.into())?;
    app.wait_for("Message 43")?;
    app.press("id:dynamic-island-reply")?;
    app.wait_for(REPLY)?;
    app.send_host_event("island-code", 42.into())?;
    app.run_for(Duration::from_millis(400))?;
    if !app.shows("Message 43") || !app.screen().matches(REPLY)? {
        return Err("new mail closed the reply being started".into());
    }
    app.press("id:dynamic-island-dismiss")?;
    app.wait_for("Message 42")
}

#[test]
fn marking_as_read_and_opening_the_mail_keep_a_typed_reply() -> Result<(), String> {
    let mut app = typed_reply()?;
    app.press("id:dynamic-island-mark-read")?;
    app.run_for(Duration::from_millis(500))?;
    app.wait_for("Couldn’t update the message")?;
    expect_reply(&app, "Unsent reply")?;
    app.press("id:dynamic-island-header")?;
    app.run_for(Duration::from_millis(500))?;
    expect_reply(&app, "Unsent reply")
}

#[test]
fn escape_asks_before_it_discards_a_typed_reply() -> Result<(), String> {
    let mut app = typed_reply()?;
    app.press("id:dynamic-island-reply")?;
    expect_reply(&app, "Unsent reply")?;
    // The first one leaves the field.
    app.press_key("Escape")?;
    expect_reply(&app, "Unsent reply")?;
    app.press_key("Escape")?;
    app.wait_for(DISCARD_HINT)?;
    expect_reply(&app, "Unsent reply")?;
    // Typing on takes the question back.
    app.type_text(REPLY, "!")?;
    app.wait_for_gone(DISCARD_HINT, WINDOW_GONE)?;
    expect_reply(&app, "Unsent reply!")?;
    app.press_key("Escape")?;
    app.press_key("Escape")?;
    app.wait_for(DISCARD_HINT)?;
    app.press_key("Escape")?;
    app.wait_for("Queued message")
}

#[test]
fn a_queued_alert_shows_how_old_its_mail_is() -> Result<(), String> {
    let mut app = typed_reply()?;
    app.run_for(Duration::from_secs(600))?;
    discard_draft(&mut app)?;
    app.wait_for("Queued message")?;
    app.wait_for("10 min ago")
}

#[test]
fn mail_deleted_while_its_alert_waited_is_not_announced() -> Result<(), String> {
    let mut app = typed_reply()?;
    app.send_host_event("remove-message", 43.into())?;
    discard_draft(&mut app)?;
    app.wait_for_gone("id:dynamic-island", WINDOW_GONE)
}

#[test]
fn an_alert_without_a_sender_says_so() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("island-unsigned", nsh_core::JsonValue::Null)?;
    app.wait_for("Delivery 43")?;
    app.wait_for("Unknown sender")
}

#[test]
fn a_quick_reply_during_sync_keeps_the_text_and_marks_other_replies_unknown() -> Result<(), String>
{
    let mut app = typed_reply()?;
    app.press("id:dynamic-island-send")?;
    app.wait_for("role:button[Save draft]")?;
    app.wait_for("text:/Other replies are unknown/")?;
    if app.screen().matches("id:dynamic-island-undo")? {
        return Err("A reply was queued before the Sent folder finished syncing".into());
    }
    match app.screen().input_text("label:Message")?.map(str::trim_end) {
        Some("Unsent reply") => Ok(()),
        text => Err(format!("unexpected reply draft {text:?}")),
    }
}

#[test]
fn a_quick_reply_with_another_outgoing_answer_stays_in_the_composer() -> Result<(), String> {
    quick_reply_held("already-replied", "text:/Sent 0 · Outbox 1/")
}

#[test]
fn a_quick_reply_after_a_cross_account_delivery_stays_in_the_composer() -> Result<(), String> {
    quick_reply_held(
        "sent-elsewhere",
        "text:/Sent via other accounts 1 · Outbox 0/",
    )
}

fn quick_reply_held(event: &'static str, summary: &str) -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.send_host_event(event, nsh_core::JsonValue::Null)?;
    app.press("Incoming mail")?;
    app.press("id:dynamic-island-send")?;
    app.wait_for("role:button[Save draft]")?;
    app.wait_for(summary)?;
    if app.screen().matches("id:dynamic-island-undo")? {
        return Err("A second reply was queued from the notification".into());
    }
    match app.screen().input_text("label:Message")?.map(str::trim_end) {
        Some("Unsent reply") => Ok(()),
        text => Err(format!("unexpected reply draft {text:?}")),
    }
}

#[test]
fn a_quick_reply_preserves_the_text_when_idle_but_sent_history_is_partial() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.send_host_event("older-sent", nsh_core::JsonValue::Null)?;
    app.press("Incoming mail")?;
    app.press("id:dynamic-island-send")?;
    app.wait_for("role:button[Save draft]")?;
    app.wait_for("text:/Older messages in Sent/")?;
    if app.screen().matches("id:dynamic-island-undo")? {
        return Err("A reply was queued despite missing Sent history".into());
    }
    match app.screen().input_text("label:Message")?.map(str::trim_end) {
        Some("Unsent reply") => Ok(()),
        text => Err(format!("unexpected reply draft {text:?}")),
    }
}

#[test]
fn a_quick_reply_quotes_the_date_in_local_time() -> Result<(), String> {
    let mut app = start_in("Asia/Shanghai");
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.press("Incoming mail")?;
    app.press("id:dynamic-island-send")?;
    app.wait_for("id:dynamic-island-undo")?;
    app.send_host_event("reply-failed", nsh_core::JsonValue::Null)?;
    // The scripted quote names the offset it was asked for.
    app.wait_for("Re: UTC+480")
}

#[test]
fn a_quick_reply_to_encrypted_mail_goes_on_in_the_composer() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.send_host_event("encrypted-mail", nsh_core::JsonValue::Null)?;
    // Its alert comes with the reply typed.
    app.press("Incoming mail")?;
    app.press("id:dynamic-island-send")?;
    // Nothing went out: the next alert has the island, without an undo.
    app.wait_for("Queued message")?;
    app.wait_for("role:button[Save draft]")?;
    match app.screen().input_text("label:Message")? {
        Some(body) if body.trim_end() == "Unsent reply" => Ok(()),
        body => Err(format!("the composer holds {body:?}")),
    }
}

/// A quick reply sent from the island, just after its undo window.
fn released_reply() -> Result<Headless, String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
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
    app.send_host_event("island-code", 42.into())?;
    app.wait_for("Message 42")?;
    app.hover("id:dynamic-island-header")?;
    app.send_host_event("island-code", 43.into())?;
    app.press("role:button[Mark as read]")?;
    app.run_for(Duration::from_millis(300))?;
    app.wait_for("Message 43")?;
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
fn a_command_failure_survives_navigation_and_comes_before_a_background_one() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Finish sync")?;
    app.press("role:button[Sync mail]")?;
    app.press("Fail sync")?;
    app.wait_for(BATCH_DETAIL)?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Account info]")?;
    app.run_for(Duration::from_millis(400))?;
    app.wait_for("FluxMail couldn’t finish this right now: the sync request was refused.")?;
    app.press(DISMISS)?;
    app.wait_for(BATCH_DETAIL)?;
    app.set_viewport(Size::new(px(340.0), px(720.0)))?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)
}

#[test]
fn a_send_failure_present_at_launch_is_visible_before_the_sync_error() -> Result<(), String> {
    let mut app = Headless::start(fixture_config(Root::of::<FailedAtStart>())).unwrap();
    app.wait_for("Send failed")?;
    app.wait_for("From before")?;
    app.press(DISMISS)?;
    app.wait_for("Couldn’t sync mail")?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)
}

#[test]
fn a_move_that_kept_private_work_reports_the_number_of_originals() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("keep-transferred", nsh_core::JsonValue::Null)?;
    app.wait_for("Copied and kept the originals")?;
    app.wait_for("Kept 2 original messages")?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)?;
    Ok(())
}

#[test]
fn an_outbox_failure_gives_way_to_a_newer_one_and_goes_with_its_entry() -> Result<(), String> {
    const NO_ROUTE: &str = "FluxMail couldn’t finish this right now: no route.";
    const TIMED_OUT: &str = "FluxMail couldn’t finish this right now: timed out.";
    const ALERT: &str = "Message from the mail server";

    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.send_host_event("outbox-failure", "no route".into())?;
    app.wait_for(NO_ROUTE)?;
    app.send_host_event("server-alert", nsh_core::JsonValue::Null)?;
    // The newer reason stands where the older did, ahead of the alert.
    app.send_host_event("outbox-failure", "timed out".into())?;
    app.wait_for(TIMED_OUT)?;
    app.press(DISMISS)?;
    app.wait_for(ALERT)?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)?;
    // It was acknowledged: failing the same way again is no news.
    app.send_host_event("outbox-failure", "timed out".into())?;
    app.settle();
    if app.shows(DISMISS) {
        return Err("an acknowledged failure was told again".into());
    }

    app.send_host_event("outbox-failure", "no route".into())?;
    app.wait_for(NO_ROUTE)?;
    app.send_host_event("server-alert", nsh_core::JsonValue::Null)?;
    app.send_host_event("outbox-failure", nsh_core::JsonValue::Null)?;
    app.wait_for(ALERT)?;
    app.press(DISMISS)?;
    app.wait_for_gone(DISMISS, WINDOW_GONE)
}

#[test]
fn only_answers_pass_a_background_sync_failure_and_every_notice_shows() -> Result<(), String> {
    let mut app = start();
    app.wait_for("Checking the mail server…")?;
    app.press("Fail sync")?;
    app.wait_for(BATCH_DETAIL)?;
    app.send_host_event("server-alert", nsh_core::JsonValue::Null)?;
    app.settle();
    if app.shows("Message from the mail server") {
        return Err("news from the server passed the notice before it".into());
    }
    app.send_host_event("fail-command", "send".into())?;
    app.send_host_event("fail-command", "move".into())?;
    for title in [
        "Couldn’t undo sending",
        "Couldn’t undo the mail change",
        "Couldn’t sync mail",
        "Message from the mail server",
    ] {
        app.wait_for(title)?;
        app.press(DISMISS)?;
    }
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
