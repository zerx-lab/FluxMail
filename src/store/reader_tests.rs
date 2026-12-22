//! The reader over the real engine and storage, with chosen answers of the
//! engine held back, refused or replaced: what DNS, a real key or a slow
//! server would decide.

use std::{
    cell::RefCell,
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
    MessageFlags, MessageSecurity, NewAccount, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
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
    nav::Nav,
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

/// What the engine answers about [`FIRST`] instead of the truth.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Script {
    security: Option<MessageSecurity>,
    authentication: Option<MessageAuthentication>,
    /// Who asks for a read receipt.
    receipt_to: Option<Correspondent>,
    /// Only the text is stored, as of a message with large attachments.
    text_only: bool,
    /// The keys are not told until the release.
    hold_keys: bool,
    /// Unlocking and reporting are not done until the release.
    hold_commands: bool,
    /// The first question for the keys fails.
    refuse_keys: RefCell<bool>,
}

struct ScriptedBackend {
    engine: SharedBackend,
    script: Rc<Script>,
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
            Query::MessageAuthentication { id: FIRST } if self.script.authentication.is_some() => {
                let script = Rc::clone(&self.script);
                Box::pin(async move {
                    Ok(Response::MessageAuthentication(
                        script.authentication.clone().unwrap(),
                    ))
                })
            }
            Query::ReaderBody {
                id: FIRST,
                local_only: true,
            } if self.script.text_only => Box::pin(async { Ok(Response::ReaderBody(None)) }),
            Query::ReaderBody { id: FIRST, .. } => {
                let (script, answer) = (Rc::clone(&self.script), self.engine.request(query));
                Box::pin(async move {
                    let mut answer = answer.await?;
                    if let Response::ReaderBody(Some(body)) = &mut answer {
                        body.security.clone_from(&script.security);
                        if script.receipt_to.is_some() {
                            body.receipt_to.clone_from(&script.receipt_to);
                        }
                    }
                    Ok(answer)
                })
            }
            query => self.engine.request(query),
        }
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        match command {
            Command::UnlockKey { .. } => {
                let released = self.released(self.script.hold_commands);
                Box::pin(async move {
                    released.await;
                    Ok(())
                })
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
    store
        .insert_messages(
            inbox,
            vec![
                message(1, from, FIRST_TEXT),
                message(2, SENDER, SECOND_TEXT),
            ],
        )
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
    open(&mut app, FIRST, FIRST_TEXT);
    (dir, app)
}

fn open(app: &mut Headless, id: MessageId, text: &str) {
    app.send_host_event("open", json!(id)).unwrap();
    app.wait_for(text).unwrap();
}

fn release(app: &mut Headless) {
    app.send_host_event("release", json!(null)).unwrap();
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
    app.on_pick_paths(Vec::new()).unwrap();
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
    // The message names no complaint address: the form says so and stays.
    app.press(SEND_REPORT).unwrap();
    app.wait_for("text:/names no complaint address/").unwrap();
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
