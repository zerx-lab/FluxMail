//! What the composer hands to the engine when a send overtakes the assessment
//! of its recipients or the saving of its draft. The engine is scripted, so
//! that each of them can take its time or fail; what it was told stands on the
//! screen, in order.

mod replies;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    future::ready,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    ComposeId, CryptoScheme, DiscoveredCertificate, Draft, EditableDraft, EncryptionRecommendation,
    GmailSettings, KeyId, KeyInfo, KeyOrigin, MessageSecurity, OutboxKind, Protection,
    ScheduledSend, SendUndo, ServerSettings,
};
use nsh_core::{
    element::desktop::window as app_window,
    platform::{Idiom, Lifecycle, Os, TimeZone},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::Headless;
use tempfile::tempdir;

use super::*;
use crate::{
    backend::Backend,
    nav::{ComposeRequest, Nav, Tab},
    pages, ui,
};

const ACCOUNT: AccountId = AccountId::new(1);
const ORIGINAL: MessageId = MessageId::new(42);
const OTHER_ORIGINAL: MessageId = MessageId::new(43);
const ADA: &str = "ada@example.org";
const GRACE: &str = "grace@example.org";
const FINGERPRINT: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
/// How long the slow engine takes to list its keys.
const SLOW: Duration = Duration::from_secs(2);
const LONG: Duration = Duration::from_secs(5);

const SEND: &str = "role:button[Send]";
const SAVE: &str = "role:button[Save draft]";
const ENCRYPT: &str = "role:button[Encrypt]";
const STOP: &str = "role:button[Stop sending]";
/// The file of the forwarded message.
const FILE: &[u8] = b"%PDF-1.7 the secret orbit";
const SEND_UNINSPECTED: &str = "role:button[Send without the check]";
const NOTHING_TOLD: &str = "Told: nothing";
const ENCRYPTED: &str = "Only the recipients can read the text and attachments";

#[derive(Clone, Copy, PartialEq)]
enum Lookup {
    Quick,
    Slow,
    Fails,
}

/// What becomes of a draft save.
#[derive(Clone, Copy, PartialEq)]
enum Saving {
    Lands,
    /// It is being sent to the server, and can no longer be taken back.
    OnItsWay,
    /// It has not started.
    Queued,
}

/// What an extension does with the file of a forwarded message.
#[derive(Clone, Copy, PartialEq)]
enum Inspector {
    /// None is installed.
    Absent,
    /// It reads the file, and blocks forwarding it.
    Blocks,
    /// It never answers about the file, and blocks any other.
    Silent,
    /// As silent, while another one finds the file dangerous.
    SilentBesideWarning,
}

/// An answer to Grace's message.
#[derive(Clone, Copy)]
struct Case {
    /// Her message was encrypted.
    encrypted: bool,
    scheme: CryptoScheme,
    /// There is a key of hers too, not only Ada's own.
    reachable: bool,
    lookup: Lookup,
    saving: Saving,
    /// Her message is forwarded with its file instead, past this inspector.
    forwards: Option<Inspector>,
    /// The first message to send is not taken into the outbox.
    refuses_first: bool,
    /// No draft can be encrypted.
    refuses_sealed: bool,
    /// Her message cannot be read any more.
    unreadable: bool,
    /// A message is taken from the outbox into the composer instead.
    edits: Option<Waiting>,
}

/// A message of this writer's own that waits in the outbox.
#[derive(Clone, Copy)]
struct Waiting {
    /// When it was scheduled to leave.
    at: Option<i64>,
    /// It is encrypted. Where her message can be read it names no original,
    /// as a forward saved as a draft does.
    sealed: bool,
    /// Its quote can be told from its text.
    quotes: bool,
}

const CASE: Case = Case {
    encrypted: true,
    scheme: CryptoScheme::OpenPgp,
    reachable: true,
    lookup: Lookup::Quick,
    saving: Saving::Lands,
    forwards: None,
    refuses_first: false,
    refuses_sealed: false,
    unreadable: false,
    edits: None,
};

struct Scripted {
    case: Case,
    replies: replies::History,
    told: Signal<Vec<String>>,
    outbox: RefCell<Vec<OutboxItem>>,
    /// The drafts in the mailbox.
    drafts: RefCell<BTreeSet<i64>>,
    fail_next_draft_lookup: Cell<bool>,
    next_draft: Cell<i64>,
    /// What the save on its way is to replace.
    replaces: Cell<Option<MessageId>>,
    /// The next message to send is not taken.
    refuses: Cell<bool>,
    /// Subsequent reads fail while the server considers a return request.
    returning: Cell<bool>,
    sender: Sender<Event>,
    events: Receiver<Event>,
}

impl Scripted {
    fn new(case: Case, told: Signal<Vec<String>>) -> Rc<Self> {
        let (sender, events) = async_channel::unbounded();
        Rc::new(Self {
            case,
            replies: replies::History::default(),
            told,
            outbox: RefCell::default(),
            drafts: RefCell::default(),
            fail_next_draft_lookup: Cell::new(false),
            next_draft: Cell::new(7),
            replaces: Cell::new(None),
            refuses: Cell::new(case.refuses_first),
            returning: Cell::new(false),
            sender,
            events,
        })
    }

    fn tell(&self, what: String) {
        self.told.update(|told| told.push(what));
    }

    fn emit(&self, event: Event) {
        self.sender.try_send(event).unwrap();
    }

    fn outbox_changed(&self) {
        self.emit(Event::OutboxChanged(self.outbox.borrow().clone()));
    }

    /// The save reaches the mailbox. Returns what tells of it.
    fn land(&self) -> Event {
        let save = self.outbox.borrow_mut().remove(0);
        let id = self.next_draft.replace(self.next_draft.get() + 1);
        let mut drafts = self.drafts.borrow_mut();
        if let Some(old) = self.replaces.take() {
            drafts.remove(&old.get());
            // The worker publishes the removal before it names the replacement.
            self.emit(Event::MessagesRemoved { ids: vec![old] });
        }
        drafts.insert(id);
        Event::DraftSaved {
            id: save.id,
            compose: save.compose,
            message: MessageId::new(id),
        }
    }

    fn queue_save(&self, draft: Draft, replaces: Option<MessageId>) {
        self.replaces.set(replaces);
        self.outbox.borrow_mut().push(OutboxItem {
            id: OutboxId::new(1),
            compose: draft.compose,
            account: ACCOUNT,
            kind: OutboxKind::SaveDraft,
            subject: draft.subject,
            to: draft.to,
            queued_at: 0,
            state: if self.case.saving == Saving::OnItsWay {
                OutboxState::Working
            } else {
                OutboxState::Queued
            },
            undo: None,
            scheduled: None,
            accepted: false,
            partial: false,
            meeting_notice: None,
            invitation_reply: None,
            undelivered: Vec::new(),
        });
        self.outbox_changed();
        if self.case.saving == Saving::Lands {
            let saved = self.land();
            self.emit(saved);
            self.outbox_changed();
        }
    }

    fn keys(&self) -> Vec<KeyInfo> {
        let key = |id, address: &str, own: bool| KeyInfo {
            id: KeyId::new(id),
            scheme: self.case.scheme,
            fingerprint: format!("{id:064X}"),
            addresses: vec![address.to_owned()],
            names: Vec::new(),
            secret: own,
            account: own.then_some(ACCOUNT),
            created: 0,
            expires: None,
            origin: KeyOrigin::Imported,
            protected: false,
            pending: false,
            verification: Default::default(),
            revoked: false,
        };
        let mut keys = vec![key(1, ADA, true)];
        if self.case.reachable {
            keys.push(key(2, GRACE, false));
        }
        keys
    }
}

fn unavailable<T>() -> Result<T, Failure> {
    Err(Failure::new(FailureKind::Unavailable, "not today"))
}

fn draft_told(what: &str, draft: &Draft, replaces: Option<MessageId>) -> String {
    let protection = match &draft.protection {
        None => "plain",
        Some(protection) if !protection.encrypt => "signed",
        Some(protection) => match (protection.scheme, protection.sign) {
            (CryptoScheme::OpenPgp, true) => "openpgp",
            (CryptoScheme::OpenPgp, false) => "unsigned openpgp",
            (CryptoScheme::Smime, true) => "smime",
            (CryptoScheme::Smime, false) => "unsigned smime",
        },
    };
    let replaces = replaces.map_or(String::new(), |id| format!(" replacing {id}"));
    format!("{what} {protection}{replaces}")
}

impl Backend for Scripted {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let answer = match query {
            Query::Keys => {
                let (lookup, keys) = (self.case.lookup, self.keys());
                return Box::pin(async move {
                    match lookup {
                        Lookup::Quick => {}
                        Lookup::Slow => timer(SLOW).await,
                        Lookup::Fails => return unavailable(),
                    }
                    Ok(Response::Keys(keys))
                });
            }
            Query::EncryptionRecommendation { reply_to, .. } => {
                Response::EncryptionRecommendation(if !self.case.reachable {
                    EncryptionRecommendation::Disable
                } else if reply_to.is_some() && self.case.encrypted {
                    EncryptionRecommendation::Encrypt
                } else {
                    EncryptionRecommendation::Available
                })
            }
            Query::MessageBody { .. } if self.case.unreadable => {
                return Box::pin(ready(unavailable()));
            }
            Query::MessageBody { id } => {
                let mut body: MessageBody = serde_json::from_value(serde_json::json!({
                    "id": id, "cc": [], "bcc": [], "reply_to": [], "attachments": []
                }))
                .unwrap();
                body.security = self.case.encrypted.then_some(MessageSecurity {
                    scheme: self.case.scheme,
                    encrypted: true,
                    decrypted: true,
                    signature: None,
                });
                Response::MessageBody(body)
            }
            Query::MessageSummary { id }
                if !matches!(id, ORIGINAL | OTHER_ORIGINAL)
                    && self.fail_next_draft_lookup.take() =>
            {
                return Box::pin(ready(unavailable()));
            }
            Query::MessageSummary { id }
                if matches!(id, ORIGINAL | OTHER_ORIGINAL)
                    || self.drafts.borrow().contains(&id.get()) =>
            {
                let mut summary = security_tests::setup_message();
                summary.id = id;
                summary.flags.draft = !matches!(id, ORIGINAL | OTHER_ORIGINAL);
                Response::MessageSummary(summary)
            }
            Query::EditableDraft { compose, source } => {
                let Some(waiting) = self.case.edits else {
                    return Box::pin(ready(unavailable()));
                };
                let mut draft: Draft = serde_json::from_value(serde_json::json!({
                    "compose": compose, "account": ACCOUNT, "identity": 1,
                    "to": [{"name": null, "address": GRACE}], "cc": [], "bcc": [],
                    "subject": "Orbit",
                    "text": waiting.quotes.then_some("> The secret orbit."),
                    "html": null, "attachments": [],
                    "reply_of": self.case.unreadable.then_some(ORIGINAL), "forward_of": null,
                    "request_receipt": false, "protection": null
                }))
                .unwrap();
                draft.protection = waiting.sealed.then_some(Protection {
                    scheme: self.case.scheme,
                    sign: true,
                    encrypt: true,
                    inline: false,
                });
                Response::EditableDraft(Box::new(EditableDraft {
                    draft,
                    text: "Hello".to_owned(),
                    html: None,
                    replaces: match source {
                        fluxmail_proto::DraftSource::Message(id) => Some(id),
                        fluxmail_proto::DraftSource::Outbox(_) => None,
                    },
                    unsigned: None,
                    schedule: waiting.at.map(|at| ScheduledSend {
                        at,
                        server_hold: true,
                    }),
                }))
            }
            Query::DiscoverCertificates { address } if address == GRACE => {
                Response::DiscoveredCertificates(vec![DiscoveredCertificate {
                    fingerprint: FINGERPRINT.to_owned(),
                    subject: "Grace Hopper".to_owned(),
                    addresses: vec![address],
                    not_before: 0,
                    not_after: None,
                    encrypted: false,
                }])
            }
            Query::QuotedDraft { request } if self.case.forwards.is_some() => {
                Response::QuotedDraft {
                    draft: serde_json::from_value(serde_json::json!({
                        "compose": request.compose, "account": ACCOUNT, "identity": 1,
                        "to": [{"name": null, "address": GRACE}], "cc": [], "bcc": [],
                        "subject": "Fwd: Orbit", "text": "The orbit.", "html": null,
                        "attachments": [{
                            "name": "orbit.pdf", "mime_type": "application/pdf",
                            "content_id": null,
                            "content": {
                                "type": "part",
                                "data": {"message": request.message, "part": "2"}
                            }
                        }],
                        "reply_of": null, "forward_of": request.message,
                        "request_receipt": false, "protection": null
                    }))
                    .unwrap(),
                    unsigned: None,
                }
            }
            Query::Attachment { .. } => Response::Attachment(fluxmail_proto::Bytes(FILE.to_vec())),
            Query::StageAttachment { .. } => Response::StageAttachment("staged".to_owned()),
            Query::QuotedDraft { request } => Response::QuotedDraft {
                draft: serde_json::from_value(serde_json::json!({
                    "compose": request.compose, "account": ACCOUNT, "identity": 1,
                    "to": [{"name": null, "address": GRACE}], "cc": [], "bcc": [],
                    "subject": "Re: Orbit", "text": "The secret orbit.", "html": null,
                    "attachments": [], "reply_of": request.message, "forward_of": null,
                    "request_receipt": false, "protection": null
                }))
                .unwrap(),
                unsigned: None,
            },
            Query::Accounts => Response::Accounts(vec![Account {
                id: ACCOUNT,
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse(ADA).unwrap(),
                settings: Some(ServerSettings::Gmail(GmailSettings::default())),
                sync_interval_secs: None,
            }]),
            Query::Identities => Response::Identities(
                serde_json::from_value(serde_json::json!([{
                    "id": 1, "account": ACCOUNT, "name": "", "address": ADA,
                    "reply_to": null, "signature": "", "is_default": true
                }]))
                .unwrap(),
            ),
            Query::ReplyActivity { source } => return self.reply_history(source),
            Query::Outbox if self.returning.get() => return Box::pin(ready(unavailable())),
            Query::Outbox => Response::Outbox(self.outbox.borrow().clone()),
            Query::Mailboxes => Response::Mailboxes(Vec::new()),
            Query::SyncStates => Response::SyncStates(Vec::new()),
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            _ => return Box::pin(ready(unavailable())),
        };
        Box::pin(ready(Ok(answer)))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        if let Command::SendReviewedReply {
            draft,
            replaces,
            timing,
            reviewed,
        } = command
        {
            assert_eq!(
                draft
                    .reply_of
                    .map(fluxmail_proto::ReplySource::Original)
                    .or_else(|| replaces.map(fluxmail_proto::ReplySource::SavedDraft)),
                Some(reviewed.source)
            );
            if let fluxmail_proto::ReplySource::SavedDraft(id) = reviewed.source {
                assert!(self.drafts.borrow().contains(&id.get()));
                self.tell(format!("reviewed {id}"));
            }
            assert_eq!(reviewed.account, ACCOUNT);
            assert!(reviewed.queued.is_empty() && reviewed.sent.is_empty());
            return self.send(match timing {
                fluxmail_proto::ReplyTiming::Now => Command::SendMessage { draft, replaces },
                fluxmail_proto::ReplyTiming::WithUndo { seconds } => Command::SendWithUndo {
                    draft,
                    replaces,
                    seconds,
                },
                fluxmail_proto::ReplyTiming::Later { at, server_hold } => Command::SendLater {
                    draft,
                    replaces,
                    at,
                    server_hold,
                },
            });
        }
        let result = match command {
            Command::SaveDraft { draft, .. }
                if self.case.refuses_sealed
                    && draft.protection.is_some_and(|option| option.encrypt) =>
            {
                unavailable()
            }
            Command::SaveDraft { draft, replaces } => {
                self.tell(draft_told("save", &draft, replaces));
                self.queue_save(draft, replaces);
                Ok(())
            }
            Command::SendMessage { .. } if self.refuses.take() => unavailable(),
            Command::SendMessage { draft, replaces } => {
                self.tell(draft_told("send", &draft, replaces));
                Ok(())
            }
            Command::SendWithUndo {
                draft, replaces, ..
            } => {
                self.tell(draft_told("hold", &draft, replaces));
                Ok(())
            }
            Command::SendLater {
                draft,
                replaces,
                at,
                server_hold,
            } => {
                let told = draft_told("schedule", &draft, replaces);
                self.tell(if self.case.edits.is_some() {
                    format!("{told} at {at}{}", if server_hold { " held" } else { "" })
                } else {
                    told
                });
                Ok(())
            }
            Command::TakeBackOutgoing { .. } if self.case.edits.is_some() => {
                self.tell("take back".to_owned());
                Ok(())
            }
            Command::EndUndoWindows => {
                self.tell("end undo".to_owned());
                Ok(())
            }
            Command::ReturnHeldOutgoing {
                id,
                account,
                compose,
            } => {
                {
                    let mut items = self.outbox.borrow_mut();
                    let item = items.first_mut().unwrap();
                    assert_eq!(
                        (id, account, compose),
                        (item.id, item.account, item.compose)
                    );
                    item.undo.as_mut().unwrap().cancellation_requested = true;
                }
                self.returning.set(true);
                self.tell("requested".to_owned());
                self.outbox_changed();
                Ok(())
            }
            Command::TakeBackOutgoing { id } => {
                if self
                    .outbox
                    .borrow()
                    .iter()
                    .any(|item| item.id == id && item.state == OutboxState::Returned)
                {
                    self.tell("claimed".to_owned());
                    self.outbox.borrow_mut().clear();
                    self.outbox_changed();
                    Ok(())
                } else {
                    Err(Failure::new(FailureKind::NotFound, "claimed elsewhere"))
                }
            }
            Command::CancelOutgoing { .. } if self.case.saving == Saving::Queued => {
                self.tell("take back".to_owned());
                self.outbox.borrow_mut().clear();
                self.outbox_changed();
                Ok(())
            }
            Command::CancelOutgoing { .. } => {
                Err(Failure::new(FailureKind::Conflict, "it is on its way"))
            }
            Command::DeleteMessages {
                messages,
                permanently: true,
            } => {
                for id in messages {
                    self.drafts.borrow_mut().remove(&id.get());
                    self.tell(format!("delete {id}"));
                }
                Ok(())
            }
            Command::ImportDiscoveredCertificate {
                address,
                fingerprint,
            } => {
                self.tell(format!("keep {fingerprint} for {address}"));
                Ok(())
            }
            Command::ReleaseStagedAttachment { .. } => Ok(()),
            _ => unavailable(),
        };
        Box::pin(ready(result))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

thread_local! {
    /// The store opens its backend through a plain function.
    static ENGINE: RefCell<Option<Rc<Scripted>>> = const { RefCell::new(None) };
}

fn composer(case: Case) -> impl IntoElement {
    composer_in(case, false)
}

fn composer_in(case: Case, workbench: bool) -> impl IntoElement {
    let told = signal(Vec::new());
    let engine = Scripted::new(case, told);
    ENGINE.set(Some(Rc::clone(&engine)));
    let store = Store::start(|| {
        let engine = ENGINE.with_borrow(Clone::clone).unwrap();
        Box::pin(ready(Ok(engine as SharedBackend)))
    });
    let prefs = Preferences::load();
    provide_context(store);
    provide_context(prefs);
    let nav = Nav::new();
    provide_context(nav);
    let extensions = crate::extensions::Extensions::new();
    provide_context(extensions);
    if case.forwards == Some(Inspector::SilentBesideWarning) {
        extensions
            .register_security_inspector(
                crate::extensions::AttachmentSecurityInspectorRegistration::new(
                    crate::extensions::ExtensionId::new("ext.warning"),
                    "Warning",
                    |_| async {
                        Ok(fluxmail_proto::AttachmentSecurityReport {
                            level: fluxmail_proto::AttachmentRiskLevel::HighRisk,
                            ..Default::default()
                        })
                    },
                ),
            )
            .leak();
    }
    if let Some(inspector) = case
        .forwards
        .filter(|inspector| *inspector != Inspector::Absent)
    {
        extensions
            .register_security_inspector(
                crate::extensions::AttachmentSecurityInspectorRegistration::new(
                    crate::extensions::ExtensionId::new("ext.inspector"),
                    "Inspector",
                    move |input| async move {
                        let forwarded = &*input.bytes == FILE;
                        if forwarded && inspector != Inspector::Blocks {
                            std::future::pending::<()>().await;
                        }
                        Ok(fluxmail_proto::AttachmentSecurityReport {
                            block_forward: forwarded || inspector == Inspector::Silent,
                            ..Default::default()
                        })
                    },
                ),
            )
            .leak();
    }
    ui::appearance::apply(prefs);

    let lookup = Rc::clone(&engine);
    on_host_event("draft-unavailable", move |_| {
        lookup.fail_next_draft_lookup.set(true)
    });
    let landing = Rc::clone(&engine);
    on_host_event("draft-lands", move |_| {
        let saved = landing.land();
        landing.emit(saved);
        landing.outbox_changed();
    });
    // The outbox tells first, and the draft is named only later.
    on_host_event("draft-lands-unnamed", move |_| {
        let saved = engine.land();
        engine.outbox_changed();
        let engine = Rc::clone(&engine);
        spawn(async move {
            timer(Duration::from_secs(1)).await;
            engine.emit(saved);
        });
    });

    let open = signal(true);
    if workbench {
        ui::provide_today();
        pages::ensure_compose_cache(nav);
        pages::provide_book();
        pages::provide_label_dialogs();
        pages::provide_export_dialog();
        nav.open_compose(ComposeRequest::Reply(ORIGINAL, None));
        on_host_event("another-draft", move |value| match value.as_str() {
            Some("new") => nav.open_compose(ComposeRequest::New),
            Some("reply") => nav.open_compose(ComposeRequest::Reply(OTHER_ORIGINAL, None)),
            _ => panic!("unexpected draft"),
        });
    }
    if case.edits.is_some() {
        let asked = stored(false);
        effect(move || {
            if store.load() == Load::Ready && !asked.with(|asked| std::mem::replace(asked, true)) {
                store.run_operation(async move {
                    pages::edit_outgoing(store, nav, OutboxId::new(9), || {})
                        .await
                        .unwrap();
                });
            }
        });
    }
    // Where the message being written comes from, once it is known.
    let request = move || {
        if case.edits.is_some() {
            match nav.active() {
                Tab::Compose(id) => nav.compose_meta(id).map(|meta| meta.request),
                _ => None,
            }
        } else if case.forwards.is_some() {
            Some(ComposeRequest::Forward(ORIGINAL))
        } else {
            Some(ComposeRequest::Reply(ORIGINAL, None))
        }
    };
    let content = move || {
        view()
            .flex_1()
            .child(text(move || {
                told.with(|told| match &told[..] {
                    [] => NOTHING_TOLD.to_owned(),
                    told => format!("Told: {}", told.join(", ")),
                })
            }))
            .child(if workbench {
                when(
                    move || store.load() == Load::Ready,
                    pages::workbench_surface,
                )
                .into_element()
            } else {
                when(
                    move || open.get() && store.load() == Load::Ready && request().is_some(),
                    move || match untracked(request) {
                        Some(request) => {
                            pages::compose_standalone(request, move || open.set(false))
                                .into_element()
                        }
                        None => view().into_element(),
                    },
                )
                .into_element()
            })
            .child(ui::notification_layer(store.notifications(), None))
    };
    if is_desktop() {
        app_window().id("main").content(content).into_element()
    } else {
        content().into_element()
    }
}

fn start(root: Root) -> Headless {
    start_on(root, Os::MacOs, Idiom::Desktop, (1200.0, 900.0))
}

fn start_phone(root: Root) -> Headless {
    start_on(root, Os::Android, Idiom::Phone, (390.0, 844.0))
}

fn start_on(root: Root, os: Os, idiom: Idiom, size: (f32, f32)) -> Headless {
    start_until(root, os, idiom, size, SEND)
}

/// The composer with a message taken from the outbox, whose main button may
/// say something else than "Send".
fn start_edit(root: Root) -> Headless {
    start_until(root, Os::MacOs, Idiom::Desktop, (1200.0, 900.0), SAVE)
}

fn start_until(
    root: Root,
    os: Os,
    idiom: Idiom,
    (width, height): (f32, f32),
    ready: &str,
) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(root.translations(crate::i18n::translations()))
    };
    config.environment.os = os;
    config.environment.idiom = idiom;
    config.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    let mut app = Headless::start(config).unwrap();
    app.wait_for(ready).unwrap();
    app
}

fn host_event(app: &mut Headless, name: &str) {
    app.send_host_event(name, nsh_core::JsonValue::Null)
        .unwrap();
}

#[component]
fn HeldReturn() -> impl IntoElement {
    let content = composer(CASE);
    let store = use_context::<Store>().unwrap();
    let engine = ENGINE.with_borrow(Clone::clone).unwrap();
    let id = OutboxId::new(11);
    let compose = ComposeId(111);
    let request = Rc::clone(&engine);
    on_host_event("undo-held", move |_| {
        request.outbox.borrow_mut().push(OutboxItem {
            id,
            account: ACCOUNT,
            compose,
            kind: OutboxKind::Send,
            subject: "Orbit".to_owned(),
            to: Vec::new(),
            queued_at: 0,
            state: OutboxState::Queued,
            undo: Some(SendUndo {
                until: i64::MAX,
                on_server: true,
                cancellation_requested: false,
            }),
            scheduled: None,
            accepted: false,
            partial: false,
            meeting_notice: None,
            invitation_reply: None,
            undelivered: Vec::new(),
        });
        request.outbox_changed();
        let request = Rc::clone(&request);
        store.run_operation(async move {
            let text = match store.undo_send(ACCOUNT, compose).await {
                Ok(UndoSend::TakenBack) => "restore",
                Ok(UndoSend::InOutbox) => "check outbox",
                Err(Message::Label("compose.undo.delivered")) => "sent",
                Err(Message::Label("compose.outbox.gone")) => "gone",
                Err(_) => "unexpected error",
            };
            request.tell(text.to_owned());
        });
    });
    on_host_event("return-status", move |value| {
        let mut item = engine.outbox.borrow().first().unwrap().clone();
        match value.as_str().unwrap() {
            "other" => {
                item.state = OutboxState::Returned;
                item.undo = None;
                engine.emit(Event::OutboxChanged(vec![
                    OutboxItem {
                        compose: ComposeId(222),
                        ..item.clone()
                    },
                    OutboxItem {
                        account: AccountId::new(2),
                        ..item.clone()
                    },
                    OutboxItem {
                        id: OutboxId::new(12),
                        ..item
                    },
                ]));
            }
            "empty" => engine.emit(Event::OutboxChanged(Vec::new())),
            "sent" => engine.emit(Event::MessageSent {
                id,
                account: ACCOUNT,
            }),
            "refused" => {
                item.undo.as_mut().unwrap().cancellation_requested = false;
                item.state =
                    OutboxState::Failed(Failure::new(FailureKind::Conflict, "cannot cancel"));
                engine.emit(Event::OutboxChanged(vec![item]));
            }
            "uncertain" => {
                item.undo = None;
                item.state =
                    OutboxState::Failed(Failure::new(FailureKind::Unconfirmed, "not confirmed"));
                engine.emit(Event::OutboxChanged(vec![item]));
            }
            status @ ("returned" | "claimed") => {
                item.state = OutboxState::Returned;
                item.undo = None;
                if status == "returned" {
                    engine.outbox.replace(vec![item.clone()]);
                } else {
                    engine.outbox.borrow_mut().clear();
                }
                engine.emit(Event::OutboxChanged(vec![item]));
            }
            _ => panic!("unexpected status"),
        }
    });
    content
}

fn ask_for_held_send() -> Headless {
    let mut app = start(Root::of::<HeldReturn>());
    host_event(&mut app, "undo-held");
    app.wait_for("Told: requested").unwrap();
    app
}

fn return_status(app: &mut Headless, status: &str) {
    app.send_host_event("return-status", status.into()).unwrap();
}

#[test]
fn a_server_return_needs_the_same_message_and_an_exclusive_local_claim() {
    let mut app = ask_for_held_send();
    return_status(&mut app, "other");
    app.run_for(LONG).unwrap();
    assert!(app.shows("Told: requested"));
    return_status(&mut app, "returned");
    app.wait_for("Told: requested, claimed, restore").unwrap();
    drop(app);

    let mut app = ask_for_held_send();
    return_status(&mut app, "claimed");
    app.wait_for("Told: requested, gone").unwrap();
}

#[test]
fn a_missing_entry_or_failed_read_does_not_undo_a_held_send() {
    let mut app = ask_for_held_send();
    return_status(&mut app, "empty");
    app.run_for(LONG).unwrap();
    assert!(app.shows("Told: requested"));
    return_status(&mut app, "sent");
    app.wait_for("Told: requested, sent").unwrap();
}

#[test]
fn a_refused_or_uncertain_return_keeps_the_only_copy_in_the_outbox() {
    for (state, title) in [
        ("refused", "The server still holds this message"),
        ("uncertain", "Sending not confirmed"),
    ] {
        let mut app = ask_for_held_send();
        return_status(&mut app, state);
        app.wait_for("Told: requested, check outbox").unwrap();
        app.wait_for(title).unwrap();
        assert!(!app.shows("Send failed"));
    }
}

#[test]
fn a_late_server_return_stays_in_the_outbox_and_clears_the_timeout_warning() {
    let mut app = ask_for_held_send();
    app.run_for(Duration::from_secs(31)).unwrap();
    app.wait_for("Told: requested, check outbox").unwrap();
    let pending = "Cancellation not confirmed";
    app.wait_for(pending).unwrap();
    return_status(&mut app, "returned");
    app.wait_for_gone(pending, LONG).unwrap();
    assert!(app.shows("Told: requested, check outbox"));
}

#[component]
fn SmimeReply() -> impl IntoElement {
    composer(Case {
        scheme: CryptoScheme::Smime,
        ..CASE
    })
}

#[test]
fn a_reply_only_smime_can_protect_is_encrypted_with_it() {
    let mut app = start(Root::of::<SmimeReply>());
    app.wait_for(ENCRYPTED).unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: send smime").unwrap();
}

/// The composer in an app whose outbox gets one more send in its undo window
/// at each `send-held`.
#[component]
fn HeldSends() -> impl IntoElement {
    let content = composer(CASE);
    let store = use_context::<Store>().unwrap();
    let prefs = use_context::<Preferences>().unwrap();
    let nav = use_context::<Nav>().unwrap();
    Residency::start(store, prefs, nav);
    let engine = ENGINE.with_borrow(Clone::clone).unwrap();
    let next = Cell::new(1);
    on_host_event("send-held", move |_| {
        let id = next.replace(next.get() + 1);
        engine.outbox.borrow_mut().push(OutboxItem {
            id: OutboxId::new(id),
            compose: fluxmail_proto::ComposeId(100),
            account: ACCOUNT,
            kind: OutboxKind::Send,
            subject: "Orbit".to_owned(),
            to: Vec::new(),
            queued_at: 0,
            state: OutboxState::Queued,
            undo: Some(SendUndo {
                until: i64::MAX,
                on_server: false,
                cancellation_requested: false,
            }),
            scheduled: None,
            accepted: false,
            partial: false,
            meeting_notice: None,
            invitation_reply: None,
            undelivered: Vec::new(),
        });
        engine.outbox_changed();
    });
    content
}

#[test]
fn a_phone_sends_what_it_holds_for_undo_when_it_goes_to_the_background() {
    let mut app = start_phone(Root::of::<HeldSends>());
    let enter = |app: &mut Headless, lifecycle| {
        app.set_environment("lifecycle", |env| env.lifecycle = lifecycle)
            .unwrap();
    };
    host_event(&mut app, "send-held");
    // Control Center or a call over the app does not end the window.
    enter(&mut app, Lifecycle::Inactive);
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));

    enter(&mut app, Lifecycle::Background);
    app.wait_for("Told: end undo").unwrap();
    // A send that was still being prepared reaches the outbox only now.
    host_event(&mut app, "send-held");
    app.wait_for("Told: end undo, end undo").unwrap();

    enter(&mut app, Lifecycle::Active);
    host_event(&mut app, "send-held");
    app.run_for(LONG).unwrap();
    assert!(app.shows("Told: end undo, end undo"));
}

#[component]
fn SlowKeys() -> impl IntoElement {
    composer(Case {
        lookup: Lookup::Slow,
        ..CASE
    })
}

#[test]
fn a_reply_sent_at_once_waits_for_its_keys_and_goes_encrypted() {
    let mut app = start(Root::of::<SlowKeys>());
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    assert!(app.shows("Checking recipients’ keys…"));
    assert!(app.shows(NOTHING_TOLD));
    app.wait_for("Told: send openpgp").unwrap();
    app.wait_for_gone(SEND, LONG).unwrap();
}

#[test]
fn a_reply_scheduled_at_once_waits_for_its_keys_and_is_queued_encrypted() {
    let mut app = start(Root::of::<SlowKeys>());
    app.press("role:button[Send later…]").unwrap();
    app.wait_for("id:schedule-next-week").unwrap();
    app.press("id:schedule-next-week").unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for("text:/^Told: schedule/").unwrap();
    assert!(app.shows("Told: schedule openpgp"));
}

#[test]
fn a_send_stopped_while_it_waits_is_not_sent_until_asked_again() {
    let mut app = start(Root::of::<SlowKeys>());
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    app.press(STOP).unwrap();
    app.wait_for_gone(STOP, LONG).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press(SEND).unwrap();
    app.wait_for("Told: send openpgp").unwrap();
}

#[component]
fn FailingKeys() -> impl IntoElement {
    composer(Case {
        lookup: Lookup::Fails,
        ..CASE
    })
}

#[test]
fn a_reply_to_an_encrypted_message_that_cannot_be_assessed_asks_before_going_plain() {
    let mut app = start(Root::of::<FailingKeys>());
    app.wait_for("text:/^Couldn’t check recipients’ keys/")
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^Not sent. The original message was encrypted/")
        .unwrap();
    app.press("role:button[Check again and send]").unwrap();
    app.wait_for("role:button[Send without encryption]")
        .unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press("role:button[Send without encryption]").unwrap();
    app.wait_for("Told: send plain").unwrap();
}

#[test]
fn a_phone_offers_to_send_without_encryption_when_keys_cannot_be_checked() {
    let mut app = start_phone(Root::of::<FailingKeys>());
    app.press(SEND).unwrap();
    app.wait_for("text:/^Not sent. The original message was encrypted/")
        .unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press("role:button[Send without encryption]").unwrap();
    app.wait_for("Told: send plain").unwrap();
    app.wait_for_gone(SEND, LONG).unwrap();
}

#[test]
fn a_phone_can_stop_a_send_that_waits() {
    let mut app = start_phone(Root::of::<SlowKeys>());
    app.press(SEND).unwrap();
    app.wait_for(STOP).unwrap();
    app.press(STOP).unwrap();
    app.wait_for_gone(STOP, LONG).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    assert!(app.screen().enabled(SEND).unwrap());
}

#[component]
fn FailingKeysOrdinary() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        lookup: Lookup::Fails,
        ..CASE
    })
}

#[test]
fn ordinary_mail_goes_out_although_its_keys_cannot_be_checked() {
    let mut app = start(Root::of::<FailingKeysOrdinary>());
    app.wait_for("text:/^Couldn’t check recipients’ keys/")
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: send plain").unwrap();
}

/// Saves the message unprotected, then turns encryption on.
fn save_then_encrypt(app: &mut Headless) {
    app.wait_for(ENCRYPT).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("Told: save plain").unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(ENCRYPT).unwrap_or(false)
    })
    .unwrap();
    app.press(ENCRYPT).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
}

#[component]
fn DraftLands() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        ..CASE
    })
}

#[test]
fn a_failed_lookup_does_not_send_without_the_original_draft_id() {
    let mut app = start(Root::of::<DraftLands>());
    app.press(SAVE).unwrap();
    app.wait_for("Told: save plain").unwrap();
    app.wait_until("save accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    host_event(&mut app, "draft-unavailable");
    app.press(SEND).unwrap();
    app.wait_for("Couldn’t queue the message for sending")
        .unwrap();
    assert!(app.shows("Told: save plain"));
    app.press(SEND).unwrap();
    app.wait_for("Told: save plain, send plain replacing 7")
        .unwrap();
}

#[test]
fn a_draft_saved_in_the_clear_is_replaced_by_each_later_save_and_the_send() {
    let mut app = start(Root::of::<DraftLands>());
    save_then_encrypt(&mut app);
    app.press(SAVE).unwrap();
    app.wait_for("Told: save plain, save openpgp replacing 7")
        .unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: save plain, save openpgp replacing 7, send openpgp replacing 8")
        .unwrap();
}

#[component]
fn DraftOnItsWay() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        saving: Saving::OnItsWay,
        ..CASE
    })
}

#[test]
fn a_send_waits_for_the_draft_on_its_way_and_replaces_it() {
    let mut app = start(Root::of::<DraftOnItsWay>());
    save_then_encrypt(&mut app);
    app.press(SEND).unwrap();
    app.wait_for("Waiting for the draft to be saved…").unwrap();
    assert!(app.shows("Told: save plain"));
    host_event(&mut app, "draft-lands");
    app.wait_for("Told: save plain, send openpgp replacing 7")
        .unwrap();
}

#[test]
fn message_options_cannot_change_while_a_draft_is_being_saved() {
    let options = [
        "role:menuitemradio[High priority]",
        "role:menuitemradio[Request read receipt]",
    ];
    let mut app = start(Root::of::<DraftOnItsWay>());
    app.press(SAVE).unwrap();
    app.wait_for("Told: save plain").unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SAVE).unwrap_or(false)
    })
    .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("Waiting for the draft to be saved…").unwrap();
    app.press("label:Priority & options").unwrap();
    for option in options {
        app.wait_for(option).unwrap();
        assert!(!app.screen().enabled(option).unwrap(), "{option}");
    }
    host_event(&mut app, "draft-lands");
    app.wait_until("the second save is accepted", LONG, |screen| {
        options
            .iter()
            .all(|option| screen.enabled(option).unwrap_or(false))
    })
    .unwrap();
}

#[test]
fn a_draft_named_only_after_the_send_is_deleted() {
    let mut app = start(Root::of::<DraftOnItsWay>());
    save_then_encrypt(&mut app);
    app.press(SEND).unwrap();
    app.wait_for("Waiting for the draft to be saved…").unwrap();
    host_event(&mut app, "draft-lands-unnamed");
    app.wait_for("Told: save plain, send openpgp").unwrap();
    app.wait_for("Told: save plain, send openpgp, delete 7")
        .unwrap();
}

#[component]
fn DraftQueued() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        saving: Saving::Queued,
        ..CASE
    })
}

#[test]
fn a_draft_save_that_has_not_started_is_taken_back_by_the_send() {
    let mut app = start(Root::of::<DraftQueued>());
    save_then_encrypt(&mut app);
    app.press(SEND).unwrap();
    app.wait_for("Told: save plain, take back, send openpgp")
        .unwrap();
}

#[component]
fn ForwardBlocked() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        forwards: Some(Inspector::Blocks),
        ..CASE
    })
}

#[test]
fn an_inspector_reads_a_forwarded_file_and_can_block_the_send() {
    let mut app = start(Root::of::<ForwardBlocked>());
    app.press(SEND).unwrap();
    app.wait_for("text:/^Sending blocked/").unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
}

#[component]
fn ForwardUninspected() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        forwards: Some(Inspector::Silent),
        ..CASE
    })
}

/// Sends, and lets the time of the silent inspector run out.
fn send_past_the_silent_inspector(app: &mut Headless) {
    app.press(SEND).unwrap();
    app.wait_for("Checking attachments…").unwrap();
    app.run_for(Duration::from_secs(31)).unwrap();
}

/// Attaches a file the silent inspector would block.
fn attach_notes(app: &mut Headless) {
    let dir = tempdir().unwrap();
    let notes = dir.path().join("notes.txt");
    std::fs::write(&notes, "Notes on the orbit").unwrap();
    app.on_open_dialog(vec![notes]).unwrap();
    app.press("role:button[Attach]").unwrap();
    app.wait_for("notes.txt").unwrap();
}

#[test]
fn a_file_whose_inspector_stays_silent_goes_out_only_once_the_writer_says_so() {
    let mut app = start(Root::of::<ForwardUninspected>());
    send_past_the_silent_inspector(&mut app);
    app.wait_for("text:/^Not sent. These attachments couldn’t be checked/")
        .unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press(SEND_UNINSPECTED).unwrap();
    app.wait_for("Told: send plain").unwrap();
}

#[component]
fn ForwardWarnedAndUninspected() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        forwards: Some(Inspector::SilentBesideWarning),
        ..CASE
    })
}

#[test]
fn what_one_inspector_found_is_told_although_another_stays_silent() {
    use nsh_testing::DialogAnswer::Press;

    let mut app = start(Root::of::<ForwardWarnedAndUninspected>());
    app.on_dialog(|_| Press("Cancel".to_owned()));
    send_past_the_silent_inspector(&mut app);
    app.run_for(LONG).unwrap();
    assert!(!app.screen().matches(SEND_UNINSPECTED).unwrap());

    app.on_dialog(|_| Press("Continue".to_owned()));
    send_past_the_silent_inspector(&mut app);
    app.wait_for(SEND_UNINSPECTED).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press(SEND_UNINSPECTED).unwrap();
    app.wait_for("Told: send plain").unwrap();
}

#[test]
fn the_offer_to_send_without_the_check_goes_when_a_file_is_added() {
    let mut app = start(Root::of::<ForwardUninspected>());
    send_past_the_silent_inspector(&mut app);
    app.wait_for(SEND_UNINSPECTED).unwrap();
    attach_notes(&mut app);
    app.wait_for_gone(SEND_UNINSPECTED, LONG).unwrap();
    send_past_the_silent_inspector(&mut app);
    app.wait_for("text:/^Sending blocked/").unwrap();
    assert!(app.shows(NOTHING_TOLD));
}

#[component]
fn ForwardUninspectedRefused() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        forwards: Some(Inspector::Silent),
        refuses_first: true,
        ..CASE
    })
}

#[test]
fn a_file_added_after_a_send_without_the_check_failed_is_checked() {
    const REFUSED: &str = "Couldn’t queue the message for sending";
    let mut app = start(Root::of::<ForwardUninspectedRefused>());
    send_past_the_silent_inspector(&mut app);
    app.wait_for(SEND_UNINSPECTED).unwrap();
    app.press(SEND_UNINSPECTED).unwrap();
    app.wait_for(REFUSED).unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.wait_for_gone(REFUSED, LONG).unwrap();
    attach_notes(&mut app);
    send_past_the_silent_inspector(&mut app);
    app.wait_for("text:/^Sending blocked/").unwrap();
    assert!(app.shows(NOTHING_TOLD));
}

#[component]
fn NoCertificate() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        scheme: CryptoScheme::Smime,
        reachable: false,
        ..CASE
    })
}

#[test]
fn a_certificate_found_for_a_recipient_is_kept_only_once_its_fingerprint_was_shown() {
    let mut app = start(Root::of::<NoCertificate>());
    app.wait_for("role:button[Find keys…]").unwrap();
    app.press("role:button[Find keys…]").unwrap();
    app.wait_for("text:/^01 23 45 67 89 AB CD EF/").unwrap();
    assert!(app.shows("Grace Hopper"));
    app.wait_for("text:/^The connection to the directory isn’t encrypted/")
        .unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press("role:button[Use this certificate]").unwrap();
    app.wait_for(&format!("Told: keep {FINGERPRINT} for {GRACE}"))
        .unwrap();
    app.wait_for("Certificate saved").unwrap();
}

/// Grace's message was encrypted, and there is no key of hers.
const NO_KEY: Case = Case {
    reachable: false,
    ..CASE
};

const TURN_OFF: &str = "role:button[Turn off encryption]";
const SEND_PLAIN: &str = "role:button[Send without encryption]";
const EXPOSES: &str = "text:/^Not sent. The original message was encrypted and this one isn’t/";

/// Sends, is asked, and only then sends unencrypted.
fn send_once_confirmed(app: &mut Headless, before: &str) {
    app.press(SEND).unwrap();
    app.wait_for(EXPOSES).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(before), "nothing may go out unasked");
    app.press(SEND_PLAIN).unwrap();
}

#[component]
fn NoKeyReply() -> impl IntoElement {
    composer(NO_KEY)
}

#[test]
fn a_reply_to_encrypted_mail_without_the_key_asks_before_it_is_sent() {
    let mut app = start(Root::of::<NoKeyReply>());
    app.wait_for("Can’t encrypt: no key for grace@example.org")
        .unwrap();
    send_once_confirmed(&mut app, NOTHING_TOLD);
    app.wait_for("Told: send plain").unwrap();
}

#[test]
fn a_reply_to_encrypted_mail_without_the_key_asks_before_it_is_scheduled() {
    let mut app = start(Root::of::<NoKeyReply>());
    app.press("role:button[Send later…]").unwrap();
    app.wait_for("id:schedule-next-week").unwrap();
    app.press("id:schedule-next-week").unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for(EXPOSES).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press(SEND_PLAIN).unwrap();
    app.wait_for("Told: schedule plain").unwrap();
}

#[component]
fn NoKeyForward() -> impl IntoElement {
    composer(Case {
        forwards: Some(Inspector::Absent),
        ..NO_KEY
    })
}

#[test]
fn a_forward_of_encrypted_mail_without_the_key_asks_before_it_is_sent() {
    let mut app = start(Root::of::<NoKeyForward>());
    send_once_confirmed(&mut app, NOTHING_TOLD);
    app.wait_for("Told: send plain").unwrap();
}

#[test]
fn a_reply_to_encrypted_mail_asks_before_its_draft_is_saved_unencrypted() {
    let mut app = start(Root::of::<NoKeyReply>());
    app.press(SAVE).unwrap();
    app.wait_for("text:/^Not saved. The original message was encrypted/")
        .unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press("role:button[Save without encryption]").unwrap();
    app.wait_for("Told: save plain").unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    // Letting the draft go unencrypted did not let the message go.
    app.press(SEND).unwrap();
    app.wait_for(EXPOSES).unwrap();
    app.run_for(LONG).unwrap();
    assert!(app.shows("Told: save plain"));
}

#[component]
fn EncryptedReply() -> impl IntoElement {
    composer(CASE)
}

#[test]
fn a_draft_of_a_reply_whose_encryption_was_turned_off_is_still_saved_encrypted() {
    let mut app = start(Root::of::<EncryptedReply>());
    app.wait_for(ENCRYPTED).unwrap();
    app.press(TURN_OFF).unwrap();
    app.press(SAVE).unwrap();
    // A signature would need her private key, which may be locked.
    app.wait_for("Told: save unsigned openpgp").unwrap();
    // The writer's choice stands for what is sent, after asking.
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    assert!(app.shows("This message can be encrypted"));
    send_once_confirmed(&mut app, "Told: save unsigned openpgp");
    // Signed, as it was left, and not encrypted.
    app.wait_for("text:/^Told: save unsigned openpgp, send signed/")
        .unwrap();
}

#[component]
fn UnsealableReply() -> impl IntoElement {
    composer(Case {
        refuses_sealed: true,
        ..CASE
    })
}

#[test]
fn a_draft_that_cannot_be_encrypted_after_all_may_be_saved_without() {
    let mut app = start(Root::of::<UnsealableReply>());
    app.wait_for(ENCRYPTED).unwrap();
    app.press(TURN_OFF).unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("text:/^Not saved. The original message was encrypted/")
        .unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.press("role:button[Save without encryption]").unwrap();
    app.wait_for("Told: save signed").unwrap();
}

#[test]
fn a_draft_saved_while_the_keys_are_looked_up_waits_and_is_encrypted() {
    let mut app = start(Root::of::<SlowKeys>());
    app.press(SAVE).unwrap();
    app.wait_for("role:button[Stop saving]").unwrap();
    assert!(app.shows(NOTHING_TOLD));
    app.wait_for("Told: save unsigned openpgp").unwrap();
}

#[component]
fn UnreadableOriginal() -> impl IntoElement {
    composer(Case {
        unreadable: true,
        ..NO_KEY
    })
}

#[test]
fn a_new_reply_that_quotes_what_cannot_be_read_any_more_asks() {
    let mut app = start(Root::of::<UnreadableOriginal>());
    send_once_confirmed(&mut app, NOTHING_TOLD);
    app.wait_for("Told: send plain").unwrap();
}

#[component]
fn PlainDraftOfUnreadable() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        unreadable: true,
        edits: Some(Waiting {
            at: None,
            sealed: false,
            quotes: true,
        }),
        ..NO_KEY
    })
}

#[component]
fn SealedDraftOfUnreadable() -> impl IntoElement {
    composer(Case {
        unreadable: true,
        edits: Some(Waiting {
            at: None,
            sealed: true,
            quotes: false,
        }),
        ..CASE
    })
}

#[test]
fn an_encrypted_draft_whose_quote_cannot_be_told_asks_before_going_unencrypted() {
    let mut app = start_edit(Root::of::<SealedDraftOfUnreadable>());
    app.press(TURN_OFF).unwrap();
    send_once_confirmed(&mut app, "Told: take back");
    app.wait_for("Told: take back, send signed").unwrap();
}

#[test]
fn a_draft_that_was_in_the_clear_goes_on_so_when_its_original_cannot_be_read() {
    let mut app = start_edit(Root::of::<PlainDraftOfUnreadable>());
    app.press(SAVE).unwrap();
    app.wait_for("Told: take back, save plain").unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^Told: take back, save plain, send plain/")
        .unwrap();
}

#[component]
fn NoKeyOrdinary() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        ..NO_KEY
    })
}

#[component]
fn NoKeyOrdinaryForward() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        forwards: Some(Inspector::Absent),
        ..NO_KEY
    })
}

#[test]
fn a_reply_to_ordinary_mail_is_saved_and_sent_without_a_question() {
    let mut app = start(Root::of::<NoKeyOrdinary>());
    app.press(SAVE).unwrap();
    app.wait_for("Told: save plain").unwrap();
    app.wait_until("the save is accepted", LONG, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^Told: save plain, send plain/")
        .unwrap();
}

#[test]
fn a_forward_of_ordinary_mail_is_sent_without_a_question() {
    let mut app = start(Root::of::<NoKeyOrdinaryForward>());
    app.press(SEND).unwrap();
    app.wait_for("Told: send plain").unwrap();
}

#[component]
fn SavedForwardEdited() -> impl IntoElement {
    composer(Case {
        encrypted: false,
        edits: Some(Waiting {
            at: None,
            sealed: true,
            quotes: true,
        }),
        ..CASE
    })
}

#[test]
fn an_encrypted_draft_that_quotes_an_unknown_original_asks_before_going_unencrypted() {
    let mut app = start_edit(Root::of::<SavedForwardEdited>());
    app.press(TURN_OFF).unwrap();
    send_once_confirmed(&mut app, "Told: take back");
    app.wait_for("Told: take back, send signed").unwrap();
}

/// 2 January 2030, a day after the tests' clock starts.
const TOMORROW: i64 = 1_893_456_000 + 86_400;
const SCHEDULE: &str = "role:button[Schedule]";
const PLANNED: &str = "text:/^Scheduled: Jan 2 12:00/";

fn scheduled(at: i64) -> Case {
    Case {
        encrypted: false,
        edits: Some(Waiting {
            at: Some(at),
            sealed: false,
            quotes: false,
        }),
        ..CASE
    }
}

#[component]
fn ScheduledEdited() -> impl IntoElement {
    composer(scheduled(TOMORROW))
}

#[test]
fn a_scheduled_message_edited_again_goes_at_the_time_it_had() {
    let mut app = start_edit(Root::of::<ScheduledEdited>());
    app.wait_for(PLANNED).unwrap();
    app.press(SCHEDULE).unwrap();
    app.wait_for(&format!(
        "Told: take back, schedule plain at {TOMORROW} held"
    ))
    .unwrap();
}

#[test]
fn a_scheduled_message_edited_again_can_be_sent_now() {
    let mut app = start_edit(Root::of::<ScheduledEdited>());
    app.press(PLANNED).unwrap();
    app.press("role:button[Don’t schedule]").unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: take back, send plain").unwrap();
}

#[component]
fn LapsedEdited() -> impl IntoElement {
    composer(scheduled(1_893_456_000 - 60))
}

#[test]
fn a_scheduled_time_that_passed_is_told_and_the_message_is_sent_at_once() {
    let mut app = start_edit(Root::of::<LapsedEdited>());
    app.wait_for("text:/^The scheduled time, .* has passed/")
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: take back, send plain").unwrap();
}

#[component]
fn LapsingEdited() -> impl IntoElement {
    composer(scheduled(1_893_456_000 + 60))
}

#[test]
fn a_scheduled_time_that_passes_while_writing_is_told() {
    let mut app = start_edit(Root::of::<LapsingEdited>());
    app.wait_for(SCHEDULE).unwrap();
    app.run_for(Duration::from_secs(61)).unwrap();
    app.wait_for("text:/^The scheduled time, .* has passed/")
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("Told: take back, send plain").unwrap();
}

#[test]
fn a_quote_is_dated_with_the_offset_its_own_day_had() {
    let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
    // 15 January and 7 July 2027.
    assert_eq!(compose::offset_minutes_in(&zone, 1_800_000_000), -300);
    assert_eq!(compose::offset_minutes_in(&zone, 1_815_000_000), -240);
}

/// The outbox keeps the ids of earlier launches: a message written now must
/// not be taken for one of them.
#[test]
fn compose_ids_keep_clear_of_those_the_outbox_holds() {
    let ahead = reserve_compose_ids(1).0 + 1_000_000_000_000;
    let item = OutboxItem {
        id: OutboxId::new(1),
        compose: fluxmail_proto::ComposeId(ahead),
        account: ACCOUNT,
        kind: OutboxKind::Send,
        subject: String::new(),
        to: Vec::new(),
        queued_at: 0,
        state: OutboxState::Queued,
        undo: None,
        scheduled: None,
        accepted: false,
        partial: false,
        meeting_notice: None,
        invitation_reply: None,
        undelivered: Vec::new(),
    };
    compose::pass_compose_ids(&[item]);
    assert!(reserve_compose_ids(10).0 > ahead);
    assert!(next_compose_id().0 > ahead + 10);
}
