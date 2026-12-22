//! The security settings' actions that need other people's servers: finding
//! a key, publishing one, and receiving a key sent from another device. The
//! app runs over its real engine; only those calls are scripted.

use std::{future::ready, time::Duration};

use fluxmail_proto::{
    DiscoveredKey, KeyOrigin, KeyPublishTarget, Keyserver, KeyserverProtocol, MailboxId,
    MessageSummary, NewAccount, RemoteSearch, SearchResult, ThreadId,
};
use nsh_core::{
    Size,
    platform::{Idiom, Os},
};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};

use super::*;
use crate::{Nav, backend::Backend};

const ADA: &str = "ada@example.org";
const GRACE: &str = "grace@example.org";
const FINGERPRINT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
const SERVER: &str = "https://keys.example.org";
const CODE: &str = "1234-5678";
/// The code the app makes for a key it sends.
const SETUP_CODE: &str = "text:/^[0-9]{4}(-[0-9]{4}){8}$/";
/// The passphrase whose change takes a while.
const SLOW: &str = "slow horse";
/// How long a server takes to answer to a published key.
const PUBLISHING: Duration = Duration::from_secs(2);
const GONE: Duration = Duration::from_secs(20);

fn answer<T: 'static>(result: Result<T, Failure>) -> BoxFuture<Result<T, Failure>> {
    Box::pin(ready(result))
}

fn refused(kind: FailureKind, message: &str) -> Failure {
    Failure::new(kind, message)
}

struct Scripted(SharedBackend);

impl Backend for Scripted {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        match query {
            Query::DiscoverKeys { address } if address.as_str() == GRACE => {
                answer(Ok(Response::DiscoveredKeys(vec![DiscoveredKey {
                    fingerprint: FINGERPRINT.to_owned(),
                    addresses: vec![GRACE.to_owned()],
                    names: vec!["Grace Hopper".to_owned()],
                    created: 1_700_000_000,
                    expires: None,
                    origin: KeyOrigin::Wkd,
                    held: false,
                }])))
            }
            Query::DiscoverKeys { address } if address.as_str() == "nobody@example.org" => {
                answer(Ok(Response::DiscoveredKeys(Vec::new())))
            }
            Query::DiscoverKeys { .. } => answer(Err(refused(
                FailureKind::Unavailable,
                "no keyserver answered",
            ))),
            Query::Search(search)
                if search.criteria.subject.as_deref() == Some("Autocrypt Setup Message") =>
            {
                answer(Ok(Response::Search(SearchResult {
                    messages: vec![setup_message()],
                    remote: RemoteSearch::NotRequested,
                    next: None,
                    snippets: Vec::new(),
                })))
            }
            query => self.0.request(query),
        }
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        match command.clone() {
            Command::ImportDiscoveredKey {
                address,
                fingerprint,
            } => answer(if address.as_str() == GRACE && fingerprint == FINGERPRINT {
                Ok(())
            } else {
                Err(refused(FailureKind::NotFound, "another key was asked for"))
            }),
            Command::PublishKey { target, .. } => Box::pin(async move {
                timer(PUBLISHING).await;
                match target {
                    KeyPublishTarget::WebKeyDirectory { address } if address.as_str() == ADA => {
                        Ok(())
                    }
                    _ => Err(refused(
                        FailureKind::Unavailable,
                        "the keyserver is resting",
                    )),
                }
            }),
            Command::ImportAutocryptSetupMessage {
                message,
                setup_code,
            } => answer(if message == MessageId::new(7) && setup_code == CODE {
                Ok(())
            } else {
                Err(refused(FailureKind::InvalidInput, "the code is wrong"))
            }),
            Command::SendAutocryptSetupMessage { .. } => answer(Ok(())),
            Command::ChangeKeyPassphrase { new, .. } if new.as_deref() == Some(SLOW) => {
                let change = self.0.send(command);
                Box::pin(async move {
                    timer(Duration::from_millis(500)).await;
                    change.await
                })
            }
            command => self.0.send(command),
        }
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.0.subscribe()
    }
}

pub(super) fn setup_message() -> MessageSummary {
    MessageSummary {
        id: MessageId::new(7),
        tags: Vec::new(),
        account: AccountId::new(1),
        mailbox: MailboxId::new(1),
        thread: ThreadId::new(7),
        subject: "Autocrypt Setup Message".to_owned(),
        from: None,
        to: Vec::new(),
        cc: Vec::new(),
        date: 1_700_000_000,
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
    }
}

/// The app's own engine in memory, with one account and one keyserver.
fn open() -> BoxFuture<Result<SharedBackend, Failure>> {
    let engine = crate::backend::open_ephemeral();
    Box::pin(async move {
        let engine = engine.await?;
        engine
            .send(Command::AddAccount(NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse(ADA).unwrap(),
            }))
            .await?;
        engine
            .send(Command::SetKeyservers {
                servers: vec![Keyserver {
                    url: SERVER.to_owned(),
                    protocol: KeyserverProtocol::Vks,
                }],
            })
            .await?;
        Ok(Rc::new(Scripted(engine)) as SharedBackend)
    })
}

#[component]
fn ScriptedApp() -> impl IntoElement {
    let shell = crate::app_shell(open, None, None);
    let nav = use_context::<Nav>().unwrap();
    // As a pressed notification does.
    on_host_event("open", move |_| nav.open_message(None, MessageId::new(7)));
    shell
}

/// The security settings on a phone.
fn phone_security() -> Headless {
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<ScriptedApp>()));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:button[Back] >> nth=0").unwrap();
    app.press("role:button[Settings]").unwrap();
    app.press("role:button[Security]").unwrap();
    app.wait_for("No key yet").unwrap();
    app
}

/// Makes a key and sends it to another device: the code shown is the only
/// copy from here on.
fn send_key(app: &mut Headless) -> Result<(), String> {
    app.press("role:button[Add a key…]")?;
    app.press("role:button[Create key]")?;
    app.wait_for_gone("role:button[Create key]", GONE)?;
    app.wait_for("role:button[/^ada@example.org, OpenPGP/]")?;
    app.press("role:button[Use on another device…]")?;
    app.wait_for(SETUP_CODE)?;
    app.press("role:button[Send to myself]")?;
    app.wait_for(
        "On its way. Keep this window open until you have entered the code on the other device.",
    )
}

fn security() -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(900.0)),
        ..EngineConfig::new(crate::configure_root(Root::of::<ScriptedApp>()))
    };
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Security]").unwrap();
    app.press("role:tab[Security]").unwrap();
    app.wait_for("No key yet").unwrap();
    app
}

#[test]
fn finding_a_key_shows_its_fingerprint_before_it_is_added() -> Result<(), String> {
    const QUERY: &str = "label:Email address";
    const FIND: &str = "role:button[Find]";
    let mut app = security();
    app.press("role:button[Find a key…]")?;
    // Without a directory only an address can be looked up.
    app.type_text(QUERY, "Grace")?;
    app.press(FIND)?;
    app.wait_for("role:alert")?;
    app.clear(QUERY)?;
    app.type_text(QUERY, "offline@example.org")?;
    app.press(FIND)?;
    app.wait_for("text:/no keyserver answered/")?;
    app.clear(QUERY)?;
    app.type_text(QUERY, "nobody@example.org")?;
    app.press(FIND)?;
    app.wait_for("Nothing found")?;
    app.clear(QUERY)?;
    app.type_text(QUERY, GRACE)?;
    app.press(FIND)?;
    app.wait_for("text:0123 4567 89AB CDEF 0123 4567 89AB CDEF 0123 4567")?;
    app.press("role:button[Add Grace Hopper]")?;
    app.wait_for("Key added. Open it to mark it as verified.")
}

#[test]
fn publishing_reports_each_servers_own_outcome() -> Result<(), String> {
    let mut app = security();
    app.press("role:button[Add a key…]")?;
    app.press("role:button[Create key]")?;
    app.wait_for_gone("role:button[Create key]", GONE)?;
    app.press("role:button[/^ada@example.org, OpenPGP/]")?;
    app.press("role:button[Publish]")?;
    app.press(&format!("role:button[Publish {ADA}]"))?;
    app.wait_for("Sent. The status is shown beside the server.")?;
    app.press(&format!("role:button[Publish {SERVER}]"))?;
    app.wait_for("text:/the keyserver is resting/")
}

/// Publishes to `target`, and turns to the passphrase before it is answered.
fn publish_then_type_a_passphrase(target: &str) -> Result<Headless, String> {
    let mut app = security();
    app.press("role:button[Add a key…]")?;
    app.press("role:button[Create key]")?;
    app.wait_for_gone("role:button[Create key]", GONE)?;
    app.press("role:button[/^ada@example.org, OpenPGP/]")?;
    app.press("role:button[Publish]")?;
    app.press(&format!("role:button[Publish {target}]"))?;
    app.press("role:button[Back]")?;
    app.press("role:button[Passphrase]")?;
    app.type_text("label:New passphrase", "battery staple")?;
    Ok(app)
}

fn typed_passphrase(app: &Headless) -> Result<Option<String>, String> {
    Ok(app
        .screen()
        .input_text("label:New passphrase")?
        .map(str::to_owned))
}

#[test]
fn a_late_failure_leaves_the_step_turned_to_alone() {
    let mut app = publish_then_type_a_passphrase(SERVER).unwrap();
    app.wait_for("Couldn’t change the security settings")
        .unwrap();
    let typed = typed_passphrase(&app).unwrap();
    assert_eq!(typed.as_deref(), Some("battery staple"));
    // The notification alone tells of it, not the passphrase's step.
    assert!(!app.shows("role:alert"));
}

#[test]
fn a_late_success_is_told_apart_from_the_step_turned_to() {
    let mut app = publish_then_type_a_passphrase(ADA).unwrap();
    app.wait_for("Sent. The status is shown beside the server.")
        .unwrap();
    app.wait_for("role:button[Dismiss notification]").unwrap();
    let typed = typed_passphrase(&app).unwrap();
    assert_eq!(typed.as_deref(), Some("battery staple"));
}

#[test]
fn a_notification_on_a_phone_asks_before_it_takes_the_setup_code_away() -> Result<(), String> {
    let mut app = phone_security();
    send_key(&mut app)?;

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.send_host_event("open", serde_json::Value::Null)?;
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)?;
    app.wait_for(SETUP_CODE)?;

    app.on_dialog(|_| DialogAnswer::Press("Close window".to_owned()));
    app.send_host_event("open", serde_json::Value::Null)?;
    app.wait_for_gone(SETUP_CODE, GONE)?;
    app.wait_for("label:Search mail")
}

#[test]
fn a_notification_on_a_desktop_keeps_the_setup_code_behind_the_mail() -> Result<(), String> {
    let mut app = security();
    send_key(&mut app)?;
    app.send_host_event("open", serde_json::Value::Null)?;
    app.wait_for_gone(SETUP_CODE, GONE)?;
    app.press("role:tab[Settings] >> nth=0")?;
    app.wait_for(SETUP_CODE)?;
    // The shortcut turns to another section, which would lose it.
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("Meta+,")?;
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)?;
    app.wait_for(SETUP_CODE)
}

#[test]
fn importing_a_key_keeps_the_code_of_the_one_sent_before() -> Result<(), String> {
    const ENTER: &str = "label:Setup code";
    let mut app = security();
    send_key(&mut app)?;
    app.press("role:radio[Receive here]")?;
    app.type_text(ENTER, CODE)?;
    app.press("role:button[Import key]")?;
    app.wait_for("Key imported.")?;
    // Entered and done with, but the window stays for the other code.
    app.wait_until("the code entered being cleared", GONE, |screen| {
        screen.input_text(ENTER).is_ok_and(|text| text == Some(""))
    })?;
    app.press("role:radio[Send from here]")?;
    app.wait_for(SETUP_CODE)
}

#[test]
fn a_change_outlives_its_dialog_but_the_passphrase_does_not() -> Result<(), String> {
    const FIELDS: [&str; 2] = ["label:New passphrase", "label:Repeat passphrase"];
    let mut app = security();
    app.press("role:button[Add a key…]")?;
    app.press("role:button[Create key]")?;
    app.wait_for_gone("role:button[Create key]", GONE)?;
    app.press("role:button[/^ada@example.org, OpenPGP/]")?;
    app.press("role:button[Passphrase]")?;
    for field in FIELDS {
        app.type_text(field, SLOW)?;
    }
    app.press("role:button[Set passphrase]")?;
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("Escape")?;
    app.wait_for("role:button[Copy fingerprint]")?;
    app.press_key("Escape")?;
    app.wait_for_gone("role:button[Copy fingerprint]", GONE)?;

    app.wait(Duration::from_secs(1))?;
    app.press("role:button[/^ada@example.org, OpenPGP/]")?;
    app.press("role:button[Passphrase]")?;
    // The key has its passphrase now, and the dialog none of it.
    app.wait_for_within("label:Current passphrase", GONE)?;
    for field in FIELDS.into_iter().chain(["label:Current passphrase"]) {
        if app.screen().input_text(field)? != Some("") {
            return Err(format!("{field} still holds a passphrase"));
        }
    }
    Ok(())
}

#[test]
fn a_setup_message_opens_only_with_its_code() -> Result<(), String> {
    const RECEIVE: &str = "role:button[Import key]";
    let mut app = security();
    app.press("role:button[Use on another device…]")?;
    app.wait_for("This account has no working OpenPGP key to send.")?;
    app.press("role:radio[Receive here]")?;
    app.wait_for("label:Setup code")?;
    app.press(RECEIVE)?;
    app.wait_for("Enter the setup code.")?;
    app.type_text("label:Setup code", "0000")?;
    app.press(RECEIVE)?;
    app.wait_for("This code doesn’t open the message.")?;
    app.clear("label:Setup code")?;
    app.type_text("label:Setup code", CODE)?;
    app.press(RECEIVE)?;
    app.wait_for_gone(RECEIVE, GONE)
}
