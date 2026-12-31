//! The reader over the real engine and storage, with chosen answers of the
//! engine held back, refused or replaced: what DNS, a real key or a slow
//! server would decide.

use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fluxmail_engine::{MailboxRecord, NewKey, NewMessage, Storage};
use fluxmail_proto::{
    Correspondent, CryptoScheme, GmailSettings, KeyOrigin, MailboxRole, MessageAuthentication,
    MessageFlags, MessageSecurity, NewAccount, ProtectedHeaders, ServerSettings,
    TranslationProvider, TranslationRequest, TranslationResult,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    EventKind, EventPayload, PayloadValue,
    file_dialog::FileRequest,
    platform::{Idiom, Os},
};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};
use serde::Deserialize;
use serde_json::json;
use tempfile::{TempDir, tempdir};

use super::*;
use crate::{
    backend::{Backend, open_ephemeral},
    extensions::{ExtensionId, Extensions, TranslationOutcome, TranslatorRegistration},
    nav::{Nav, SettingsSection},
};

const OWNER: &str = "ada@example.org";
const SENDER: &str = "grace@example.org";
/// The message the script is about, and the newer one beside it.
const FIRST: MessageId = MessageId::new(1);
const SECOND: MessageId = MessageId::new(2);
const FIRST_TEXT: &str = "The lens is clean.";
const SECOND_TEXT: &str = "The dome is open.";
const GONE: Duration = Duration::from_secs(5);
/// Longer than a released answer takes to arrive.
const SETTLED: Duration = Duration::from_millis(300);

const SCRIPT: &str = "script.json";
const MARK: &str = "id:reader-trust";
const BAR: &str = "id:reader-protection";
const UNLOCK: &str = "id:reader-protection >> role:button[Unlock key…]";
const RETRY: &str = "id:reader-protection >> role:button[Try again]";
const OPTIONS: &str = "role:button[More reading options]";
const SEND_REPORT: &str = "role:button[Send report]";
const HTML: &str = "id:reader-html";
const PAY: &str = "https://example.com/pay";
const PAY_PAGE: &str = "<p><a href=\"https://example.com/pay\">Pay now</a></p>";

/// What the engine answers about [`FIRST`] instead of the truth.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Script {
    security: Option<MessageSecurity>,
    authentication: Option<MessageAuthentication>,
    /// Who asks for a read receipt.
    receipt_to: Option<Correspondent>,
    /// The subject its sender signed or encrypted.
    protected_subject: Option<String>,
    /// Its page, already safe to show.
    html: Option<String>,
    /// The person allowed its sender one remote image.
    remote_allowed: bool,
    /// The address it names for complaints.
    abuse_contact: Option<String>,
    /// Only the text is stored, as of a message with large attachments.
    text_only: bool,
    /// The keys are not told until the release.
    hold_keys: bool,
    /// Unlocking and reporting are not done until the release.
    hold_commands: bool,
    /// Another client changed the meeting before the next reply or retry.
    reply_conflict: bool,
    /// The first question for the keys fails.
    refuse_keys: RefCell<bool>,
    /// The first check of the sender fails, and the next one is not done
    /// until the release.
    refuse_authentication: RefCell<bool>,
    /// The check of the sender is not done until the release.
    hold_authentication: bool,
    /// Once a key was unlocked or removed, the body is not told until the
    /// release.
    hold_reopening: bool,
}

struct ScriptedBackend {
    engine: SharedBackend,
    script: Rc<Script>,
    keys_changed: Rc<Cell<bool>>,
    /// Whether the check of the sender was refused once.
    refused: Cell<bool>,
    /// Closed by the release.
    gate: Receiver<()>,
}

thread_local! {
    static GATE: RefCell<Option<Sender<()>>> = const { RefCell::new(None) };
}

static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl ScriptedBackend {
    fn released(&self, held: bool) -> impl Future<Output = ()> + 'static {
        let gate = held.then(|| self.gate.clone());
        async move {
            if let Some(gate) = gate {
                while gate.recv().await.is_ok() {}
            }
        }
    }
}

impl Backend for ScriptedBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        match query {
            Query::Keys if self.script.refuse_keys.replace(false) => {
                Box::pin(async { Err(Failure::new(FailureKind::Unavailable, "the keys are away")) })
            }
            Query::Keys => {
                let released = self.released(self.script.hold_keys);
                let answer = self.engine.request(query);
                Box::pin(async move {
                    released.await;
                    answer.await
                })
            }
            Query::MessageAuthentication { id: FIRST }
                if self.script.refuse_authentication.replace(false) =>
            {
                self.refused.set(true);
                Box::pin(async { Err(Failure::new(FailureKind::Unavailable, "no network")) })
            }
            Query::MessageAuthentication { id: FIRST } if self.script.authentication.is_some() => {
                let script = Rc::clone(&self.script);
                let released = self.released(self.refused.get() || self.script.hold_authentication);
                Box::pin(async move {
                    released.await;
                    Ok(Response::MessageAuthentication(
                        script.authentication.clone().unwrap(),
                    ))
                })
            }
            Query::RemoteHtml { id: FIRST } if self.script.html.is_some() => {
                let html = self.script.html.clone();
                Box::pin(async move { Ok(Response::RemoteHtml(html)) })
            }
            Query::AbuseContact { message: FIRST } if self.script.abuse_contact.is_some() => {
                let contact = self.script.abuse_contact.clone();
                Box::pin(async move { Ok(Response::AbuseContact(contact)) })
            }
            Query::ReaderBody {
                id: FIRST,
                local_only: true,
            } if self.script.text_only => Box::pin(async { Ok(Response::ReaderBody(None)) }),
            Query::ReaderBody { id: FIRST, .. } => {
                let (script, answer) = (Rc::clone(&self.script), self.engine.request(query));
                let released = self.released(script.hold_reopening && self.keys_changed.get());
                Box::pin(async move {
                    released.await;
                    let mut answer = answer.await?;
                    if let Response::ReaderBody(Some(body)) = &mut answer {
                        body.security.clone_from(&script.security);
                        if script.html.is_some() {
                            body.safe_html.clone_from(&script.html);
                        }
                        if script.remote_allowed {
                            body.remote_allowed = true;
                            body.loadable_remote = 1;
                        }
                        if script.receipt_to.is_some() {
                            body.receipt_to.clone_from(&script.receipt_to);
                        }
                        if script.protected_subject.is_some() {
                            body.protected_headers = Some(Box::new(ProtectedHeaders {
                                subject: script.protected_subject.clone(),
                                ..ProtectedHeaders::default()
                            }));
                        }
                    }
                    Ok(answer)
                })
            }
            Query::Translate(request) => Box::pin(async move {
                if request.texts.len() > TranslationRequest::MAX_SEGMENTS {
                    return Err(Failure::new(FailureKind::InvalidInput, "too many segments"));
                }
                Ok(Response::Translate(TranslationResult {
                    provider: request.provider,
                    detected_source: None,
                    translations: request.texts.iter().map(|text| translated(text)).collect(),
                }))
            }),
            query => self.engine.request(query),
        }
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        match command {
            Command::RetryOutgoing { .. }
            | Command::RespondToInvitation {
                response: fluxmail_proto::InvitationResponse::Declined,
                ..
            } if self.script.reply_conflict => {
                Box::pin(async { Err(Failure::new(FailureKind::Conflict, "meeting changed")) })
            }
            Command::UnlockKey { .. } => {
                let released = self.released(self.script.hold_commands);
                let keys_changed = Rc::clone(&self.keys_changed);
                Box::pin(async move {
                    released.await;
                    keys_changed.set(true);
                    Ok(())
                })
            }
            Command::RemoveKey { .. } => {
                self.keys_changed.set(true);
                self.engine.send(command)
            }
            Command::ReportAbuse { .. } => {
                let released = self.released(self.script.hold_commands);
                let done = self.engine.send(command);
                Box::pin(async move {
                    released.await;
                    done.await
                })
            }
            command => self.engine.send(command),
        }
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.engine.subscribe()
    }
}

/// What the script makes of `text` in every language.
fn translated(text: &str) -> String {
    format!("[{text}]")
}

fn open_scripted() -> BoxFuture<Result<SharedBackend, Failure>> {
    let script = std::fs::read(data_dir().unwrap().join(SCRIPT)).unwrap();
    let script = Rc::new(serde_json::from_slice(&script).unwrap());
    let (sender, gate) = async_channel::unbounded();
    GATE.replace(Some(sender));
    let engine = open_ephemeral();
    Box::pin(async move {
        Ok(Rc::new(ScriptedBackend {
            engine: engine.await?,
            script,
            keys_changed: Rc::default(),
            refused: Cell::new(false),
            gate,
        }) as SharedBackend)
    })
}

#[component]
fn ScriptedApp() -> impl IntoElement {
    let shell = crate::app_shell(open_scripted, None, None);
    let nav = use_context::<Nav>().unwrap();
    // As a pressed notification does.
    on_host_event("open", move |id| {
        nav.open_message(None, serde_json::from_value(id.clone()).unwrap());
    });
    on_host_event("release", |_| drop(GATE.take()));
    let (store, prefs) = (use_store(), use_preferences());
    on_host_event("outbox", move |items| {
        store.apply(Event::OutboxChanged(
            serde_json::from_value(items.clone()).unwrap(),
        ));
    });
    on_host_event("remove-keys", move |_| {
        spawn(async move {
            for key in store.message_keys().await.unwrap_or_default() {
                assert!(store.remove_key(key.id).await.is_ok());
            }
        });
    });
    on_host_event("translator", move |id| {
        prefs.set_translation_provider(id.as_str().unwrap().to_owned());
    });
    on_host_event("translation-settings", move |_| {
        nav.open_settings(SettingsSection::Translation);
    });
    on_host_event("translate-513", move |_| {
        spawn(async move {
            let texts: Vec<String> = (0..513).map(|line| format!("line {line}")).collect();
            let expected: Vec<String> = texts.iter().map(|text| translated(text)).collect();
            let result = store
                .translate(TranslationRequest {
                    provider: TranslationProvider::GoogleFree,
                    source: None,
                    target: "en".to_owned(),
                    texts,
                })
                .await;
            store.notifications().done(match result {
                Ok(result) if result.translations == expected => "All in order",
                Ok(_) => "Mixed up",
                Err(_) => "Refused",
            });
        });
    });
    use_context::<Extensions>()
        .unwrap()
        .register_translator(TranslatorRegistration::new(
            ExtensionId::new("short"),
            "Short",
            |_| async {
                Ok(TranslationOutcome {
                    detected_source: None,
                    translations: vec!["Only the subject".to_owned()],
                })
            },
        ))
        .leak();
    shell
}

fn storage(data: &Path) -> SqliteStorage {
    SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap()
}

fn message(uid: u32, from: &str, text: &str) -> NewMessage {
    let person = |address: &str| Correspondent {
        name: None,
        address: address.to_owned(),
    };
    NewMessage {
        uid,
        subject: format!("Subject {uid}"),
        date: 1_700_000_000 + i64::from(uid),
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        from: Some(person(from)),
        to: vec![person(OWNER)],
        raw: Some(
            format!(
                "From: {from}\r\nTo: {OWNER}\r\nSubject: Subject {uid}\r\nMessage-ID: <{uid}@example.org>\r\nContent-Type: text/plain\r\n\r\n{text}"
            )
            .into_bytes(),
        ),
        ..NewMessage::default()
    }
}

fn invitation_message() -> NewMessage {
    let mut first = message(1, SENDER, FIRST_TEXT);
    first.raw = Some(
        format!(
            "From: {SENDER}\r\nTo: {OWNER}\r\nSubject: Subject 1\r\nMessage-ID: <1@example.org>\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=meeting\r\n\r\n\
         --meeting\r\nContent-Type: text/plain\r\n\r\n{FIRST_TEXT}\r\n\
         --meeting\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\n\
         BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
         UID:review@example.org\r\nSEQUENCE:2\r\nDTSTAMP:20260101T120000Z\r\n\
         DTSTART:20300101T090000Z\r\nDTEND:20300101T100000Z\r\nSUMMARY:Lens review\r\n\
         ORGANIZER:mailto:{SENDER}\r\nATTENDEE;RSVP=TRUE:mailto:{OWNER}\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n--meeting--\r\n"
        )
        .into_bytes(),
    );
    first
}

/// The app on [`FIRST`], which is from `from`.
fn start(from: &str, script: &serde_json::Value) -> (TempDir, Headless) {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join(SCRIPT), script.to_string()).unwrap();
    let mut store = storage(dir.path());
    let (account, _) = store
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(OWNER).unwrap(),
        })
        .unwrap();
    store
        .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    let inbox = store
        .insert_mailbox(
            account.id,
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
    let first = if script.get("meeting").is_some() {
        invitation_message()
    } else {
        message(1, from, FIRST_TEXT)
    };
    store
        .insert_messages(inbox, vec![first, message(2, SENDER, SECOND_TEXT)])
        .unwrap();
    store
        .put_key(NewKey {
            scheme: CryptoScheme::OpenPgp,
            fingerprint: "0123456789ABCDEF0123456789ABCDEF01234567".to_owned(),
            addresses: vec![OWNER.to_owned()],
            names: Vec::new(),
            secret: true,
            account: Some(account.id),
            created: 1_700_000_000,
            expires: None,
            origin: KeyOrigin::Imported,
            protected: true,
            pending: false,
            revoked: false,
            public: Vec::new(),
        })
        .unwrap();
    drop(store);

    let mut config = EngineConfig {
        viewport: Size::new(px(1280.0), px(860.0)),
        ..EngineConfig::new(crate::configure_root(Root::of::<ScriptedApp>()))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for(SECOND_TEXT).unwrap();
    let shown = if script.get("html").is_some() {
        HTML
    } else {
        FIRST_TEXT
    };
    open(&mut app, FIRST, shown);
    (dir, app)
}

fn open(app: &mut Headless, id: MessageId, text: &str) {
    app.send_host_event("open", json!(id)).unwrap();
    app.wait_for(text).unwrap();
}

fn release(app: &mut Headless) {
    app.send_host_event("release", json!(null)).unwrap();
}

#[test]
fn retrying_or_changing_a_reply_explains_a_meeting_conflict() {
    const CHANGED: &str = "The invitation or reply has changed, or the reply is being sent. Check the latest invitation and the outbox.";
    const ADDRESS: &str = "That address is already added.";
    const DISMISS: &str = "role:button[Dismiss notification]";
    let (dir, mut app) = start(SENDER, &json!({"meeting": true, "reply_conflict": true}));
    dismiss_sync_notice(&mut app);
    app.wait_for("role:button[Accept]").unwrap();
    app.press("role:button[Accept]").unwrap();
    app.wait_for("Reply failed · Accept").unwrap();
    app.wait_for("Send failed").unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone("Send failed", GONE).unwrap();

    app.press("role:button[Try again]").unwrap();
    app.wait_for("Couldn’t update the outbox").unwrap();
    app.wait_for(CHANGED).unwrap();
    assert!(!app.shows(ADDRESS));
    app.press(DISMISS).unwrap();
    app.wait_for_gone(CHANGED, GONE).unwrap();

    app.press("role:button[Decline]").unwrap();
    app.wait_for(CHANGED).unwrap();
    assert!(!app.shows(ADDRESS));
    assert!(app.shows("Reply failed · Accept"));
    assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);
}

#[test]
fn an_open_invitation_follows_only_its_own_version_until_the_server_accepts() {
    use fluxmail_proto::{ComposeId, InvitationReply, InvitationResponse, OutboxKind};

    const ACCEPT: &str = "role:button[Accept]";
    const CANCEL: &str = "role:button[Cancel reply…]";
    let (dir, mut app) = start(SENDER, &json!({"meeting": true}));
    app.wait_for(ACCEPT).unwrap();
    let account = AccountId::new(1);
    let entry = |id, account, sequence| OutboxItem {
        id: OutboxId::new(id),
        compose: ComposeId(0),
        account,
        kind: OutboxKind::Send,
        subject: "Accepted: Lens review".to_owned(),
        to: Vec::new(),
        queued_at: 0,
        state: OutboxState::Queued,
        undo: None,
        scheduled: None,
        accepted: false,
        partial: false,
        undelivered: Vec::new(),
        meeting_notice: None,
        invitation_reply: Some(InvitationReply {
            message: FIRST,
            uid: "review@example.org".to_owned(),
            sequence,
            recurrence_id: None,
            response: InvitationResponse::Accepted,
        }),
    };
    // Neither an earlier request with the same UID nor another account's
    // copy applies to the invitation that is open.
    let mut items = vec![entry(1, AccountId::new(2), 2), entry(2, account, 1)];
    app.send_host_event("outbox", json!(items)).unwrap();
    assert!(!app.screen().matches(CANCEL).unwrap());
    assert!(app.screen().enabled(ACCEPT).unwrap());
    items.push(entry(3, account, 2));
    app.send_host_event("outbox", json!(items)).unwrap();
    app.wait_for("Reply queued · Accept").unwrap();
    app.wait_for(CANCEL).unwrap();
    assert!(!app.screen().enabled(ACCEPT).unwrap());

    items.last_mut().unwrap().state = OutboxState::Working;
    app.send_host_event("outbox", json!(items)).unwrap();
    app.wait_for("Sending reply · Accept").unwrap();
    assert!(!app.screen().matches(CANCEL).unwrap());
    assert!(!app.screen().enabled("role:button[Decline]").unwrap());

    // Persist the confirmed state before the outbox announces it, as a
    // worker does. Filing the sent copy can fail after successful delivery.
    let mut db = storage(dir.path());
    let mut record = db
        .invitation(account, "review@example.org", "")
        .unwrap()
        .unwrap();
    record.response = Some(InvitationResponse::Accepted);
    assert!(db.put_invitation(&record).unwrap());
    drop(db);
    let sent = items.last_mut().unwrap();
    sent.accepted = true;
    sent.state = OutboxState::Failed(Failure::new(FailureKind::Unavailable, "filing failed"));
    app.send_host_event("outbox", json!(items)).unwrap();
    app.wait_for("text:/^Accepted$/").unwrap();
    assert!(!app.screen().matches(CANCEL).unwrap());
    assert!(!app.screen().enabled(ACCEPT).unwrap());
    assert!(app.screen().enabled("role:button[Decline]").unwrap());
    assert!(app.shows(FIRST_TEXT));
}

/// Clicks a link to [`PAY`] in the message's page.
fn click_link(app: &mut Headless) {
    let page = app.screen().id(HTML).unwrap();
    let click = json!({"type": "link", "href": PAY, "text": "Pay now"}).to_string();
    app.engine().control().dispatch_event(
        page,
        EventKind::Message,
        EventPayload::Map(vec![("data", PayloadValue::Str(click.as_str().into()))]),
    );
}

/// Gives what should not happen the time to happen.
fn linger(app: &mut Headless) {
    assert!(app.wait_until("nothing", SETTLED, |_| false).is_err());
}

/// A task that touches state of a message that was left panics; NSH catches
/// it, so only the hook tells.
fn watch_panics() {
    let next = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.lock().unwrap().push(info.to_string());
        next(info);
    }));
}

fn assert_no_panics() {
    // The hook takes the lock when this assertion fails.
    let panics = std::mem::take(&mut *PANICS.lock().unwrap());
    assert!(panics.is_empty(), "{panics:?}");
}

fn security(decrypted: bool, status: Option<&str>) -> serde_json::Value {
    json!({
        "scheme": "open_pgp",
        "encrypted": true,
        "decrypted": decrypted,
        "signature": status.map(|status| json!({
            "status": status, "signer": "Someone", "fingerprint": null
        })),
    })
}

/// A failure the domain asks to reject, of a message that `arrived` or not.
fn rejected(arrived: bool) -> serde_json::Value {
    json!({
        "dkim": [],
        "arc": {
            "result": "none", "instances": 0, "failed_instance": null, "reason": null,
            "sealers": []
        },
        "reported": [],
        "dmarc": {
            "result": "fail", "reason": null, "from_domain": "example.org",
            "record_domain": "example.org", "policy": "reject", "subdomain_policy": null,
            "effective_policy": "reject", "percent": null, "dkim_alignment": "relaxed",
            "spf_alignment": "relaxed", "dkim_aligned": false, "spf_aligned": false
        },
        "arrived": arrived
    })
}

/// Notices show one at a time, and the account here cannot sync: with its
/// notice gone, only the test's own can show.
fn dismiss_sync_notice(app: &mut Headless) {
    const SYNC: &str = "Couldn’t sync mail";
    app.wait_for(SYNC).unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.wait_for_gone(SYNC, GONE).unwrap();
}

fn translate(app: &mut Headless) {
    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Translate this message]").unwrap();
}

#[test]
fn more_segments_than_one_request_holds_translate_in_order() {
    let (_dir, mut app) = start(SENDER, &json!({}));
    app.send_host_event("translate-513", json!(null)).unwrap();
    app.wait_for("All in order").unwrap();
}

#[test]
fn the_protected_subject_is_the_one_translated() {
    let (_dir, mut app) = start(SENDER, &json!({"protected_subject": "Real plans"}));
    app.wait_for("Real plans").unwrap();
    translate(&mut app);
    app.wait_for(&translated(FIRST_TEXT)).unwrap();
    assert!(app.shows(&translated("Real plans")));
    assert!(!app.shows(&translated("Subject 1")));
}

#[test]
fn a_missing_translation_service_gets_no_replacement() {
    let (_dir, mut app) = start(SENDER, &json!({}));
    dismiss_sync_notice(&mut app);
    app.send_host_event("translator", json!("ext.gone"))
        .unwrap();
    translate(&mut app);
    app.wait_for("text:/This service isn’t available/").unwrap();
    linger(&mut app);
    assert!(app.shows(FIRST_TEXT));
    assert!(!app.shows(&translated(FIRST_TEXT)));
    app.send_host_event("translation-settings", json!(null))
        .unwrap();
    app.wait_for("ext.gone (not available)").unwrap();
}

#[test]
fn a_translation_with_texts_missing_is_an_error_and_keeps_the_original() {
    let (_dir, mut app) = start(SENDER, &json!({}));
    dismiss_sync_notice(&mut app);
    app.send_host_event("translator", json!("short")).unwrap();
    translate(&mut app);
    app.wait_for("text:/returned an incomplete answer/")
        .unwrap();
    assert!(app.shows(FIRST_TEXT));
    assert!(!app.shows("Only the subject"));
}

#[test]
fn a_key_that_opens_after_the_message_was_left_changes_nothing() {
    const PASSPHRASE: &str = "label:Passphrase";
    watch_panics();
    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(false, None), "hold_commands": true}),
    );
    app.wait_for(UNLOCK).unwrap();
    app.press(UNLOCK).unwrap();
    app.wait_for(PASSPHRASE).unwrap();
    app.type_text(PASSPHRASE, "the right one").unwrap();
    app.press("role:button[Unlock]").unwrap();
    open(&mut app, SECOND, SECOND_TEXT);
    app.wait_for_gone(PASSPHRASE, GONE).unwrap();
    release(&mut app);
    linger(&mut app);
    assert!(app.shows(SECOND_TEXT));
    assert_no_panics();
}

#[test]
fn an_unlocked_key_is_not_called_wrong_while_the_message_reopens() {
    const PASSPHRASE: &str = "label:Passphrase";
    const WRONG: &str = "text:/it doesn't open this message/";
    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(false, None), "hold_reopening": true}),
    );
    app.wait_for(UNLOCK).unwrap();
    app.press(UNLOCK).unwrap();
    app.wait_for(PASSPHRASE).unwrap();
    app.type_text(PASSPHRASE, "the right one").unwrap();
    app.press("role:button[Unlock]").unwrap();
    app.wait_for("Opening the message…").unwrap();
    assert!(!app.screen().matches(WRONG).unwrap());
    // The script keeps the message closed: now another key is needed.
    release(&mut app);
    app.wait_for(WRONG).unwrap();
}

#[test]
fn a_link_clicked_during_the_sender_check_asks_and_says_why() {
    let (_dir, mut app) = start(
        SENDER,
        &json!({
            "html": PAY_PAGE, "authentication": rejected(true), "hold_authentication": true
        }),
    );
    click_link(&mut app);
    app.wait_for_within(
        "The sender check hadn't finished when you opened this link.",
        GONE,
    )
    .unwrap();
    assert!(app.screen().opened_urls().is_empty());
    // The open question tells what the check found.
    release(&mut app);
    app.wait_for("This message may not come from the sender it shows.")
        .unwrap();
    assert!(app.screen().opened_urls().is_empty());
}

#[test]
fn a_link_clicked_during_the_sender_check_opens_once_the_sender_is_cleared() {
    let mut authentication = rejected(true);
    authentication["dmarc"]["result"] = json!("pass");
    authentication["dmarc"]["dkim_aligned"] = json!(true);
    let (_dir, mut app) = start(
        SENDER,
        &json!({
            "html": PAY_PAGE, "authentication": authentication, "hold_authentication": true
        }),
    );
    // A double click opens one page.
    click_link(&mut app);
    click_link(&mut app);
    assert!(app.screen().opened_urls().is_empty());
    release(&mut app);
    app.wait_until("the page", GONE, |screen| screen.opened_urls() == [PAY])
        .unwrap();
    linger(&mut app);
    assert_eq!(app.screen().opened_urls(), [PAY]);
}

#[test]
fn a_link_opens_as_usual_when_the_sender_cannot_be_checked() {
    let (_dir, mut app) = start(
        SENDER,
        &json!({"html": PAY_PAGE, "refuse_authentication": true}),
    );
    app.wait_for(MARK).unwrap();
    click_link(&mut app);
    app.wait_until("the page", GONE, |screen| screen.opened_urls() == [PAY])
        .unwrap();
}

#[test]
fn an_allowed_senders_images_are_not_called_blocked_during_the_check() {
    const REMOTE: &str = "id:reader-remote-content";
    let (_dir, mut app) = start(
        SENDER,
        &json!({
            "html": "<img src=\"https://pics.example/sky.png\" width=\"300\" height=\"200\">",
            "remote_allowed": true,
            "authentication": rejected(true),
            "hold_authentication": true
        }),
    );
    linger(&mut app);
    assert!(!app.screen().matches(REMOTE).unwrap());
    release(&mut app);
    app.wait_for("role:button[Blocked 1 remote item · Suspicious]")
        .unwrap();
}

#[test]
fn an_allowed_sender_loads_nothing_in_mail_that_fails_a_check_nobody_enforces() {
    const REMOTE: &str = "id:reader-remote-content";
    const LOAD_ONCE: &str = "role:menuitem[Load once]";
    let mut failed_here = rejected(true);
    failed_here["dmarc"]["policy"] = json!("none");
    failed_here["dmarc"]["effective_policy"] = json!("none");
    // SPF passes here for a server that the receiving one did not see.
    let mut failed_there = failed_here.clone();
    failed_there["dmarc"]["result"] = json!("pass");
    failed_there["dmarc"]["spf_aligned"] = json!(true);
    failed_there["reported"] = json!([{
        "authserv_id": "mx.example.org", "spf": null, "dkim": [], "dmarc": "fail",
        "dmarc_domain": "example.org"
    }]);
    for authentication in [failed_here, failed_there] {
        let (_dir, mut app) = start(
            SENDER,
            &json!({
                "html": "<img src=\"https://pics.example/sky.png\" width=\"300\" height=\"200\">",
                "remote_allowed": true,
                "authentication": authentication
            }),
        );
        app.wait_for("role:button[Blocked 1 remote item]").unwrap();
        // The verdict stays quiet: the domain asks for nothing to be done.
        app.press(MARK).unwrap();
        app.wait_for("id:reader-trust-card >> text:Sender not confirmed")
            .unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone("id:reader-trust-card", GONE).unwrap();

        app.press(REMOTE).unwrap();
        app.wait_for(LOAD_ONCE).unwrap();
        assert!(
            !app.screen()
                .matches("role:menuitem[Always allow this sender]")
                .unwrap()
        );
        app.press(LOAD_ONCE).unwrap();
        app.wait_for_gone(REMOTE, GONE).unwrap();
    }
}

#[test]
fn an_abuse_report_is_not_addressed_before_the_sender_is_checked() {
    const TO: &str = "label:Send to";
    let (_dir, mut app) = start(
        SENDER,
        &json!({
            "authentication": rejected(true),
            "hold_authentication": true,
            "abuse_contact": "attacker@evil.example"
        }),
    );
    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Report abuse…]").unwrap();
    app.wait_for("text:/names attacker@evil.example for complaints/")
        .unwrap();
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
    release(&mut app);
    linger(&mut app);
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
}

#[test]
fn a_change_of_other_keys_leaves_the_message_on_screen() {
    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(true, Some("valid")), "hold_reopening": true}),
    );
    app.send_host_event("remove-keys", json!(null)).unwrap();
    linger(&mut app);
    assert!(app.shows(FIRST_TEXT));
    release(&mut app);
    linger(&mut app);
    assert!(app.shows(FIRST_TEXT));
}

#[test]
fn trying_the_sender_check_again_shows_that_it_runs() {
    const AGAIN: &str = "id:reader-trust-card >> role:button[Try again]";
    let (_dir, mut app) = start(
        SENDER,
        &json!({"authentication": rejected(true), "refuse_authentication": true}),
    );
    app.wait_for(MARK).unwrap();
    app.press(MARK).unwrap();
    app.wait_for(AGAIN).unwrap();
    assert!(app.screen().enabled(AGAIN).unwrap());
    app.press(AGAIN).unwrap();
    app.wait_until("the check to run", GONE, |screen| {
        screen.enabled(AGAIN) == Ok(false)
    })
    .unwrap();
    release(&mut app);
    app.wait_for("Suspicious").unwrap();
}

#[test]
fn keys_still_on_their_way_are_not_called_missing() {
    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(false, None), "hold_keys": true}),
    );
    app.wait_for("Looking for a key that opens it…").unwrap();
    assert!(!app.screen().matches(UNLOCK).unwrap());
    release(&mut app);
    app.wait_for(UNLOCK).unwrap();
}

#[test]
fn keys_that_cannot_be_read_are_not_called_missing() {
    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(false, None), "refuse_keys": true}),
    );
    app.wait_for("The keys on this device couldn't be read. Try again.")
        .unwrap();
    assert!(!app.screen().matches(UNLOCK).unwrap());
    app.press(RETRY).unwrap();
    app.wait_for(UNLOCK).unwrap();
    app.wait_for("Unlock your key to read it.").unwrap();
    assert!(!app.screen().matches(RETRY).unwrap());
}

#[test]
fn only_a_valid_signature_joins_the_quiet_mark() {
    for (status, title, alarming) in [
        ("unknown_key", "Signature not checked", false),
        ("unsupported", "Signature not supported", false),
        ("unverified", "Signed, key not verified", false),
        ("invalid", "Signature invalid", true),
    ] {
        let (_dir, mut app) = start(SENDER, &json!({"security": security(true, Some(status))}));
        app.wait_for(&format!("{BAR} >> text:{title}")).unwrap();
        assert!(!app.shows("Encrypted and signed"), "{status}");
        // Only what is wrong is read out when it turns up.
        assert_eq!(
            app.screen()
                .count(&format!("role:alert >> text:{title}"))
                .unwrap(),
            usize::from(alarming),
            "{status}"
        );
    }

    let (_dir, mut app) = start(
        SENDER,
        &json!({"security": security(true, Some("valid")), "authentication": rejected(true)}),
    );
    app.wait_for(MARK).unwrap();
    assert!(!app.screen().matches(BAR).unwrap());
    app.press(MARK).unwrap();
    app.wait_for("id:reader-trust-card >> text:Encrypted and signed")
        .unwrap();
}

#[test]
fn a_report_done_after_the_message_was_left_says_so_and_no_more() {
    watch_panics();
    let (_dir, mut app) = start(SENDER, &json!({"hold_commands": true}));
    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Report abuse…]").unwrap();
    app.wait_for(SEND_REPORT).unwrap();
    app.type_text("label:Send to", "abuse@example.net").unwrap();
    app.press(SEND_REPORT).unwrap();
    open(&mut app, SECOND, SECOND_TEXT);
    app.wait_for_gone(SEND_REPORT, GONE).unwrap();
    release(&mut app);
    app.wait_for("Report queued").unwrap();
    linger(&mut app);
    assert!(app.shows(SECOND_TEXT));
    assert_no_panics();
}

#[test]
fn the_owners_unsent_copy_has_no_mark_but_a_forgery_of_it_does() {
    let (_dir, mut app) = start(OWNER, &json!({"authentication": rejected(false)}));
    linger(&mut app);
    assert!(!app.screen().matches(MARK).unwrap());
    assert!(!app.shows("Suspicious"));
    drop(app);

    // The same address and verdict, but a server received it.
    let (_dir, mut app) = start(OWNER, &json!({"authentication": rejected(true)}));
    app.wait_for("Suspicious").unwrap();
    drop(app);

    // Someone else's message never counts as the owner's.
    let (_dir, mut app) = start(SENDER, &json!({"authentication": rejected(false)}));
    app.wait_for("Suspicious").unwrap();
}

#[test]
fn a_message_with_two_from_fields_is_suspicious_and_says_why() {
    let mut authentication = rejected(true);
    authentication["dmarc"]["result"] = json!("none");
    authentication["dmarc"]["from_domain"] = json!(null);
    authentication["dmarc"]["several_from"] = json!(true);
    let (_dir, mut app) = start(SENDER, &json!({"authentication": authentication}));
    app.wait_for("Suspicious").unwrap();
    app.press(MARK).unwrap();
    app.wait_for("This may not be from example.org").unwrap();
    app.wait_for("text:/names its sender more than once/")
        .unwrap();
}

#[test]
fn a_receipt_is_asked_for_without_the_whole_message_and_only_once() {
    const RECEIPT: &str = "id:reader-receipt";
    let (_dir, mut app) = start(
        SENDER,
        &json!({"text_only": true, "receipt_to": {"name": null, "address": SENDER}}),
    );
    app.wait_for(RECEIPT).unwrap();
    app.press("id:reader-receipt >> role:button[Ignore]")
        .unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();

    // The body still carries the request when the message is opened again.
    open(&mut app, SECOND, SECOND_TEXT);
    open(&mut app, FIRST, FIRST_TEXT);
    linger(&mut app);
    assert!(!app.screen().matches(RECEIPT).unwrap());
}
#[test]
fn printing_what_was_decrypted_asks_first() {
    let (_dir, mut app) = start(SENDER, &json!({"security": security(true, None)}));
    app.on_open_dialog(Vec::new()).unwrap();
    app.answer_dialogs_myself();
    let asked = |app: &mut Headless| {
        app.press_key("Meta+p").unwrap();
        let dialog = app.pending_dialog().unwrap();
        assert_eq!(
            dialog.title.as_deref(),
            Some("Print this encrypted message?")
        );
    };
    asked(&mut app);
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    linger(&mut app);
    assert!(app.screen().file_requests().is_empty());

    asked(&mut app);
    app.answer_dialog(DialogAnswer::Press("Print readable text".to_owned()))
        .unwrap();
    app.wait_until("the page handed to the browser", GONE, |screen| {
        matches!(screen.file_requests(), [FileRequest::OpenPath(_)])
    })
    .unwrap();
    let page = match app.screen().file_requests() {
        [FileRequest::OpenPath(page)] => Path::new(page),
        other => panic!("{other:?}"),
    };
    assert!(std::fs::read_to_string(page).unwrap().contains(FIRST_TEXT));
    std::fs::remove_dir_all(page.parent().unwrap()).unwrap();
}

#[test]
fn a_suspicious_sender_stands_out_and_leads_to_a_fraud_report() {
    let (dir, mut app) = start(SENDER, &json!({"authentication": rejected(true)}));
    let outbox = || storage(dir.path()).outbox(None).unwrap();
    app.wait_for("Suspicious").unwrap();
    // It turns up after the message, so it is read out.
    assert!(
        app.screen()
            .matches(&format!("role:alert >> {MARK}"))
            .unwrap()
    );
    app.press(MARK).unwrap();
    app.wait_for("This may not be from example.org").unwrap();
    app.press("id:reader-trust-card >> role:button[Report abuse…]")
        .unwrap();
    app.wait_for(SEND_REPORT).unwrap();

    // Leaving sends nothing.
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SEND_REPORT, GONE).unwrap();
    assert!(outbox().is_empty());

    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Report abuse…]").unwrap();
    app.wait_for(SEND_REPORT).unwrap();
    // The message names no complaint address: the form asks for one.
    app.press(SEND_REPORT).unwrap();
    app.wait_for("Enter the address to send the report to.")
        .unwrap();
    assert!(outbox().is_empty());
    app.type_text("label:Send to", "abuse@example.net").unwrap();

    // Escape asks before it drops what was typed.
    let asked = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&asked);
    app.on_dialog(move |dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard this report?"));
        seen.store(true, Ordering::SeqCst);
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press_key("escape").unwrap();
    app.wait_until("the question", GONE, |_| asked.load(Ordering::SeqCst))
        .unwrap();
    assert!(app.screen().enabled(SEND_REPORT).unwrap());
    app.press(SEND_REPORT).unwrap();
    app.wait_for("Report queued").unwrap();
    app.wait_for_gone(SEND_REPORT, GONE).unwrap();
    drop(app);

    let entries = outbox();
    let [entry] = entries.as_slice() else {
        panic!("expected one queued message: {entries:?}");
    };
    let raw = storage(dir.path()).outbox_raw(entry.item.id).unwrap();
    let source = String::from_utf8(raw.unwrap()).unwrap();
    assert!(source.contains("abuse@example.net"), "{source}");
    assert!(source.contains("Feedback-Type: fraud"), "{source}");
}
