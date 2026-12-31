//! New mail alerts from the engine's event to the system's notification and
//! back, and the alert settings when the engine refuses them.

use std::{
    cell::Cell,
    future::ready,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    CodeExposure, Correspondent, MailboxId, MessageSummary, NewMailSettings, ThreadId,
};
use nsh_core::{
    EventKind, EventPayload, PayloadValue, ROOT_ID,
    element::desktop::{current_window, window as app_window},
    notifications::{Notification, NotificationCommand, NotificationEvent},
    platform::{Idiom, Os},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::{backend::Backend, nav::Nav, pages, ui};

const ACCOUNT: AccountId = AccountId::new(1);
const INBOX: MailboxId = MailboxId::new(7);
const BOSS: &str = "boss@example.org";
/// Longer than mail is gathered into one alert.
const GATHERED: Duration = Duration::from_secs(1);
/// Carries a sign-in code.
const CODE: i64 = 50;
/// Quotes what may be a code, which the engine does not offer as one.
const AMBIGUOUS: i64 = 55;
/// Has a number in its subject, and a text that cannot be read.
const UNREADABLE: i64 = 60;
/// From here on, messages are gone.
const DELETED: i64 = 100;

struct AlertBackend {
    events: Receiver<Event>,
    /// The store hears events as long as this lives.
    _sender: Sender<Event>,
    /// The first question for the settings fails.
    refuse_settings: Cell<bool>,
}

fn summary(id: MessageId) -> MessageSummary {
    let sender = if id.get() == 9 { "Ada" } else { "Grace" };
    MessageSummary {
        id,
        tags: Vec::new(),
        account: ACCOUNT,
        mailbox: INBOX,
        thread: ThreadId::new(id.get()),
        subject: match id.get() {
            CODE => "Your code is 482913".to_owned(),
            AMBIGUOUS => "验证码 010196".to_owned(),
            _ => format!("Subject {id}"),
        },
        from: Some(Correspondent {
            name: Some(sender.to_owned()),
            address: format!("{}@example.org", sender.to_lowercase()),
        }),
        to: Vec::new(),
        cc: Vec::new(),
        date: id.get(),
        flags: Default::default(),
        keywords: Vec::new(),
        size: 0,
        has_attachments: None,
        preview: Some(format!("Private text {id}")),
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

impl Backend for AlertBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        Box::pin(ready(match query {
            Query::Accounts => Ok(Response::Accounts(Vec::new())),
            Query::Mailboxes => Ok(Response::Mailboxes(Vec::new())),
            Query::SyncStates => Ok(Response::SyncStates(Vec::new())),
            Query::Outbox => Ok(Response::Outbox(Vec::new())),
            Query::SenderLogos => Ok(Response::SenderLogos(Vec::new())),
            Query::SiteIcons => Ok(Response::SiteIcons(Vec::new())),
            Query::Tags => Ok(Response::Tags(Vec::new())),
            Query::SavedSearches => Ok(Response::SavedSearches(Vec::new())),
            Query::ReplyReminders => Ok(Response::ReplyReminders(Vec::new())),
            Query::PendingOperations => Ok(Response::PendingOperations(Vec::new())),
            Query::SenderPolicies => Ok(Response::SenderPolicies(Default::default())),
            Query::ScreenedSenders => Ok(Response::ScreenedSenders(Vec::new())),
            Query::MessageSummary { id } if id.get() >= DELETED => {
                Err(Failure::new(FailureKind::NotFound, "no such message"))
            }
            Query::MessageSummary { id } => Ok(Response::MessageSummary(summary(id))),
            Query::ReaderBody { id, .. } if id.get() != UNREADABLE => {
                let code = (id.get() == CODE).then(|| serde_json::json!({"code": "482913"}));
                Ok(Response::ReaderBody(Some(
                    serde_json::from_value(serde_json::json!({
                        "id": id, "cc": [], "bcc": [], "reply_to": [], "attachments": [],
                        "verification_code": code
                    }))
                    .unwrap(),
                )))
            }
            Query::CodeExposure { id } if id.get() != UNREADABLE => {
                Ok(Response::CodeExposure(match id.get() {
                    CODE => CodeExposure::Recognized,
                    AMBIGUOUS => CodeExposure::Possible,
                    _ => CodeExposure::None,
                }))
            }
            Query::NewMailSettings if !self.refuse_settings.replace(false) => {
                Ok(Response::NewMailSettings(NewMailSettings {
                    folders: Vec::new(),
                    vip: vec![EmailAddress::parse(BOSS).unwrap()],
                }))
            }
            _ => Err(Failure::new(FailureKind::Unavailable, "not scripted")),
        }))
    }

    fn send(&self, _: Command) -> BoxFuture<Result<(), Failure>> {
        Box::pin(ready(Err(Failure::new(
            FailureKind::Unavailable,
            "the change was refused",
        ))))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

#[component]
fn AlertFixture() -> impl IntoElement {
    let store = Store::start(|| {
        let (sender, events) = async_channel::unbounded();
        let backend: SharedBackend = Rc::new(AlertBackend {
            events,
            _sender: sender,
            refuse_settings: Cell::new(true),
        });
        Box::pin(ready(Ok(backend)))
    });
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
    provide_context(alerts);
    on_host_event("rules", move |rules| {
        prefs.set_alert_rules(serde_json::from_value(rules.clone()).unwrap());
    });
    on_host_event("follow-ups", move |events| {
        for event in serde_json::from_value::<Vec<Event>>(events.clone()).unwrap() {
            store.apply(event);
        }
    });
    on_host_event("startup-reminders", move |reminders| {
        store
            .reply_reminders
            .set(serde_json::from_value(reminders.clone()).unwrap());
    });
    on_host_event("new-mail", move |event| {
        let ids = |key: &str| {
            event
                .get(key)
                .map_or_else(Vec::new, |ids| serde_json::from_value(ids.clone()).unwrap())
        };
        store.apply(Event::NewMail {
            account: ACCOUNT,
            messages: ids("messages"),
            vip: ids("vip"),
            personal: ids("personal"),
        });
    });
    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .on_close_press(move |reason| residency.close_main_window(reason))
        .content(move || {
            residency.bind_main_window(current_window());
            view()
                .flex_1()
                .child(when(
                    move || store.load() == Load::Ready,
                    move || {
                        view()
                            .child(text(move || match nav.pending_message() {
                                Some(id) => format!("Opening {id} in {:?}", nav.folder(store)),
                                None => "Nothing opened".to_owned(),
                            }))
                            .child(pages::notifications_settings_surface())
                    },
                ))
                .child(ui::notification_layer(store.notifications(), None))
        })
}

fn start() -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(1600.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(Root::of::<AlertFixture>().translations(crate::i18n::translations()))
    };
    config.environment.os = Os::Windows;
    config.environment.idiom = Idiom::Desktop;
    config.environment.notifications = true;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Nothing opened").unwrap();
    app
}

fn report(app: &mut Headless, fields: Vec<(&'static str, PayloadValue)>) {
    app.engine().control().dispatch_event(
        ROOT_ID,
        EventKind::Notification,
        EventPayload::Map(fields),
    );
    app.run_for(Duration::from_millis(20)).unwrap();
}

/// The person the system asks for the permission, undecided until then.
struct Person {
    answer: &'static str,
    /// How often they were asked.
    asked: usize,
}

const WILLING: Person = Person {
    answer: "granted",
    asked: 0,
};

/// Plays the system until the app asks nothing more of it; the
/// notifications it showed.
fn system(app: &mut Headless, person: &mut Person) -> Vec<Notification> {
    let mut shown = Vec::new();
    loop {
        let commands: Vec<NotificationCommand> = app
            .screen()
            .commands()
            .iter()
            .filter_map(|(_, command)| match command {
                nsh_core::Command::Notification(command) => Some(command.clone()),
                _ => None,
            })
            .collect();
        app.clear_commands();
        if commands.is_empty() {
            return shown;
        }
        for command in commands {
            match command {
                NotificationCommand::Permission { id, ask } => {
                    person.asked += usize::from(ask);
                    let permission = if person.asked > 0 {
                        person.answer
                    } else {
                        "default"
                    };
                    report(
                        app,
                        vec![
                            (NotificationEvent::ID, PayloadValue::Number(id.into())),
                            (
                                NotificationEvent::PERMISSION,
                                PayloadValue::Str(permission.to_owned()),
                            ),
                        ],
                    );
                }
                NotificationCommand::Show { id, notification } => {
                    shown.push(notification);
                    report(
                        app,
                        vec![
                            (NotificationEvent::ID, PayloadValue::Number(id.into())),
                            (NotificationEvent::SHOWN, PayloadValue::Bool(true)),
                        ],
                    );
                }
                _ => {}
            }
        }
    }
}

fn arrive(app: &mut Headless, event: serde_json::Value) {
    app.send_host_event("new-mail", event).unwrap();
}

/// What the system shows for `event` once it was gathered.
fn alerted(app: &mut Headless, person: &mut Person, event: serde_json::Value) -> Vec<Notification> {
    arrive(app, event);
    app.run_for(GATHERED).unwrap();
    system(app, person)
}

fn rules(app: &mut Headless, rules: serde_json::Value) {
    app.send_host_event("rules", rules).unwrap();
}

fn follow_ups(app: &mut Headless, events: Vec<Event>) {
    app.send_host_event("follow-ups", serde_json::to_value(events).unwrap())
        .unwrap();
    app.run_for(Duration::from_millis(20)).unwrap();
}

fn reply_due(message: MessageId, due: i64) -> Vec<Event> {
    vec![
        Event::ReplyRemindersChanged(vec![ReplyReminder {
            account: ACCOUNT,
            message,
            due,
            fired: true,
        }]),
        Event::FollowUpNeeded {
            messages: vec![message],
        },
    ]
}

fn withdrawn(app: &Headless) -> Vec<String> {
    app.screen()
        .commands()
        .iter()
        .filter_map(|(_, command)| match command {
            nsh_core::Command::Notification(NotificationCommand::Close(id)) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_reply_closes_only_its_own_system_notice_even_after_a_restart() {
    let (mut app, mut person) = (
        start(),
        Person {
            asked: 1,
            ..WILLING
        },
    );
    let message = MessageId::new(9);
    let old = ReplyReminder {
        message,
        account: ACCOUNT,
        due: 90,
        fired: true,
    };
    // As during startup the store has the snapshot before its event loop,
    // with no corresponding in-app notice or new alert.
    app.send_host_event("startup-reminders", serde_json::to_value([old]).unwrap())
        .unwrap();
    assert!(system(&mut app, &mut person).is_empty());
    follow_ups(&mut app, vec![Event::ReplyRemindersChanged(Vec::new())]);
    assert_eq!(withdrawn(&app), ["reply:9:90"]);
    app.clear_commands();

    follow_ups(&mut app, reply_due(message, 100));
    let shown = system(&mut app, &mut person);
    assert_eq!(shown.first().unwrap().id, "reply:9:100");
    let pending = Event::TaskReminder {
        message,
        subject: "Later".into(),
        at: 200,
    };
    follow_ups(
        &mut app,
        vec![pending, Event::ReplyRemindersChanged(Vec::new())],
    );
    assert_eq!(withdrawn(&app), ["reply:9:100"]);
    let later = system(&mut app, &mut person);
    assert_eq!(later.first().unwrap().id, "task:9:200");
    app.wait_for("You have an email to follow up on.").unwrap();
    app.press("role:button[Open message]").unwrap();
    assert_eq!(withdrawn(&app), ["task:9:200"]);
    assert_eq!(person.asked, 1);
}

#[test]
fn an_answer_keeps_a_task_that_joined_a_reply_notification_but_removal_closes_both() {
    let (mut app, mut person) = (
        start(),
        Person {
            asked: 1,
            ..WILLING
        },
    );
    let message = MessageId::new(9);
    follow_ups(&mut app, reply_due(message, 100));
    let shown = system(&mut app, &mut person);
    assert_eq!(shown.first().unwrap().id, "reply:9:100");
    // The task arrives after the system has already shown the reply alert.
    follow_ups(
        &mut app,
        vec![
            Event::TaskReminder {
                message,
                subject: "Same deadline".into(),
                at: 100,
            },
            Event::ReplyRemindersChanged(Vec::new()),
        ],
    );
    assert!(withdrawn(&app).is_empty());
    assert!(system(&mut app, &mut person).is_empty());
    app.wait_for("You have an email to follow up on.").unwrap();
    follow_ups(
        &mut app,
        vec![Event::MessagesRemoved { ids: vec![message] }],
    );
    assert_eq!(withdrawn(&app), ["reply:9:100"]);
    assert!(!app.shows("You have an email to follow up on."));
    assert_eq!(person.asked, 1);
}

#[test]
fn a_pressed_reply_notice_opens_the_message_and_withdraws_its_in_app_copy() {
    let (mut app, mut person) = (
        start(),
        Person {
            asked: 1,
            ..WILLING
        },
    );
    follow_ups(&mut app, reply_due(MessageId::new(9), 100));
    let shown = system(&mut app, &mut person);
    app.wait_for("Your sent message is still waiting for a reply.")
        .unwrap();
    report(
        &mut app,
        vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(shown.first().unwrap().id.clone()),
        )],
    );
    app.wait_for("Opening 9 in Some(MailboxId(7))").unwrap();
    assert!(!app.shows("Your sent message is still waiting for a reply."));
    assert_eq!(withdrawn(&app), ["reply:9:100"]);
}

#[test]
fn a_task_and_an_unanswered_message_share_one_private_notification_at_the_same_instant() {
    let (mut app, mut person) = (
        start(),
        Person {
            asked: 1,
            ..WILLING
        },
    );
    let message = MessageId::new(9);
    let task = |at| Event::TaskReminder {
        message,
        subject: "Confidential proposal".into(),
        at,
    };
    let mut events = reply_due(message, 100);
    events.push(task(100));
    follow_ups(&mut app, events);
    let shown = system(&mut app, &mut person);
    assert_eq!(person.asked, 1);
    assert_eq!(shown.len(), 1);
    let notice = shown.first().unwrap();
    assert!(matches!(notice.id.as_str(), "task:9:100" | "reply:9:100"));
    for secret in ["Confidential", "Subject", "Private", "Ada", "example.org"] {
        assert!(!notice.title.contains(secret) && !notice.body.contains(secret));
    }
    app.wait_for("role:button[Open message]").unwrap();
    // The same message can have an independent alarm at a different time.
    follow_ups(&mut app, vec![task(200)]);
    let later = system(&mut app, &mut person);
    assert_eq!(later.len(), 1);
    assert_eq!(later.first().unwrap().id, "task:9:200");
    let press = |app: &mut Headless, id: &str| {
        report(
            app,
            vec![(NotificationEvent::PRESSED, PayloadValue::Str(id.into()))],
        );
    };
    press(&mut app, "task:9:100:unexpected");
    assert!(app.shows("Nothing opened"));
    app.press_window_close("main").unwrap();
    press(&mut app, &notice.id);
    assert!(app.window_state("main").unwrap().unwrap().visible);
    app.wait_for("Opening 9 in Some(MailboxId(7))").unwrap();
    app.wait_for("role:button[Open message]").unwrap();
    press(&mut app, "task:9:200");
    assert!(!app.shows("role:button[Open message]"));
    follow_ups(&mut app, reply_due(message, 100));
    assert!(system(&mut app, &mut person).is_empty());
    assert!(!app.shows("role:button[Open message]"));
}

#[test]
fn a_reply_alert_respects_quiet_hours_off_and_permission_without_prompting() {
    let (mut app, mut person) = (start(), WILLING);
    let message = MessageId::new(9);
    let body = "Your sent message is still waiting for a reply.";
    follow_ups(&mut app, reply_due(message, 10));
    assert!(system(&mut app, &mut person).is_empty());
    assert_eq!(person.asked, 0);
    app.wait_for(body).unwrap();
    follow_ups(&mut app, vec![Event::ReplyRemindersChanged(Vec::new())]);
    assert!(!app.shows(body));

    person.asked = 1; // Permission already granted in system settings.
    rules(
        &mut app,
        serde_json::json!({"quiet":{"enabled":true,"start":0,"end":0}}),
    );
    follow_ups(&mut app, reply_due(message, 20));
    assert!(system(&mut app, &mut person).is_empty());
    app.wait_for(body).unwrap();
    rules(&mut app, serde_json::json!({"scope":"off"}));
    follow_ups(&mut app, reply_due(message, 30));
    assert!(system(&mut app, &mut person).is_empty());
    app.wait_for(body).unwrap();
    rules(&mut app, serde_json::json!({"scope":"important"}));
    follow_ups(&mut app, reply_due(message, 40));
    let shown = system(&mut app, &mut person);
    assert_eq!(shown.len(), 1);
    let notice = shown.first().unwrap();
    assert_eq!(notice.title, "Reply reminder");
    assert_eq!(notice.body, body);
    assert_eq!(person.asked, 1);
    app.wait_for("Subject 9").unwrap();

    // A reply or cancellation during the local subject lookup, and a
    // deleted message, must not leave a stale alert behind.
    let mut cancelled = reply_due(message, 50);
    cancelled.push(Event::ReplyRemindersChanged(Vec::new()));
    follow_ups(&mut app, cancelled);
    follow_ups(&mut app, reply_due(MessageId::new(DELETED), 60));
    assert!(system(&mut app, &mut person).is_empty());
    assert!(!app.shows(body));
}

#[test]
fn mail_arriving_together_is_one_notification_and_a_press_opens_the_newest() {
    let (mut app, mut person) = (start(), WILLING);
    arrive(&mut app, serde_json::json!({"messages": [1, 2]}));
    app.run_for(Duration::from_millis(300)).unwrap();
    arrive(&mut app, serde_json::json!({"messages": [3, 4, 9]}));
    app.run_for(GATHERED).unwrap();
    let shown = system(&mut app, &mut person);
    assert_eq!(person.asked, 1);
    let [notice] = &shown[..] else {
        panic!("one notification: {shown:?}");
    };
    assert_eq!(notice.title, "5 new messages");
    assert_eq!(
        notice.body,
        "Ada: Subject 9\nGrace: Subject 4\nGrace: Subject 3\nand 2 more"
    );

    app.press_window_close("main").unwrap();
    assert!(!app.window_state("main").unwrap().unwrap().visible);
    report(
        &mut app,
        vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(notice.id.clone()),
        )],
    );
    assert!(app.window_state("main").unwrap().unwrap().visible);
    app.wait_for("Opening 9 in Some(MailboxId(7))").unwrap();

    // Mail after that is an alert of its own.
    let shown = alerted(&mut app, &mut person, serde_json::json!({"messages": [5]}));
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title, "Grace");
    assert_eq!(shown[0].body, "Subject 5\nPrivate text 5");
}

#[test]
fn the_newest_is_told_by_date_and_deleted_mail_does_not_count() {
    let (mut app, mut person) = (start(), WILLING);
    // Newest first, as some servers list it.
    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [9, 4, 3, 2]}),
    );
    assert_eq!(shown[0].title, "4 new messages");
    assert_eq!(
        shown[0].body,
        "Ada: Subject 9\nGrace: Subject 4\nGrace: Subject 3\nand 1 more"
    );
    report(
        &mut app,
        vec![(
            NotificationEvent::PRESSED,
            PayloadValue::Str(shown[0].id.clone()),
        )],
    );
    app.wait_for("Opening 9 in Some(MailboxId(7))").unwrap();

    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [1, DELETED]}),
    );
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title, "Grace");
    let event = serde_json::json!({"messages": [DELETED]});
    assert!(alerted(&mut app, &mut person, event).is_empty());
}

#[test]
fn the_lock_screen_never_shows_a_code_or_what_may_be_one() {
    let (mut app, mut person) = (start(), WILLING);
    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [CODE]}),
    );
    assert_eq!(
        (shown[0].title.as_str(), shown[0].body.as_str()),
        ("Grace", "Sent you a verification code")
    );
    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [1, CODE, UNREADABLE]}),
    );
    assert_eq!(
        shown[0].body,
        "Grace: Sent you a message\nGrace: Sent you a verification code\nGrace: Subject 1"
    );
    // Neither the subject nor the preview of what may be one.
    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [AMBIGUOUS]}),
    );
    assert_eq!(
        (shown[0].title.as_str(), shown[0].body.as_str()),
        ("Grace", "Sent you a message")
    );
}

#[test]
fn a_notification_of_deleted_mail_says_so_and_stays_in_the_folder() {
    let (mut app, mut person) = (start(), WILLING);
    let shown = alerted(&mut app, &mut person, serde_json::json!({"messages": [1]}));
    let gone = shown[0].id.replace('1', &DELETED.to_string());
    report(
        &mut app,
        vec![(NotificationEvent::PRESSED, PayloadValue::Str(gone))],
    );
    app.wait_for("This message was deleted or moved").unwrap();
    assert!(app.shows("Nothing opened"));
}

#[test]
fn a_refused_permission_shows_nothing_and_is_asked_for_once() {
    let mut app = start();
    let mut person = Person {
        answer: "denied",
        asked: 0,
    };
    for _ in 0..2 {
        let event = serde_json::json!({"messages": [1]});
        assert!(alerted(&mut app, &mut person, event).is_empty());
        assert_eq!(person.asked, 1);
    }
}

#[test]
fn the_scope_picks_important_contacts_and_people_or_nothing() {
    let (mut app, mut person) = (start(), WILLING);
    rules(&mut app, serde_json::json!({"scope": "important"}));
    let shown = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [1, 2, 9], "vip": [1], "personal": [9]}),
    );
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].body, "Ada: Subject 9\nGrace: Subject 1");
    let automated = serde_json::json!({"messages": [2]});
    assert!(alerted(&mut app, &mut person, automated).is_empty());

    rules(&mut app, serde_json::json!({"scope": "off"}));
    let event = serde_json::json!({"messages": [1], "vip": [1], "personal": [1]});
    assert!(alerted(&mut app, &mut person, event).is_empty());
}

#[test]
fn quiet_hours_over_midnight_hold_alerts_back_until_they_end() {
    let (mut app, mut person) = (start(), WILLING);
    // The test starts at midnight.
    rules(
        &mut app,
        serde_json::json!({"quiet": {"enabled": true, "start": 1320, "end": 1}}),
    );
    let night = serde_json::json!({"messages": [1]});
    assert!(alerted(&mut app, &mut person, night).is_empty());
    app.run_for(Duration::from_secs(60)).unwrap();
    let shown = alerted(&mut app, &mut person, serde_json::json!({"messages": [2]}));
    assert_eq!(shown.len(), 1, "only the mail after the quiet hours");
    assert_eq!(shown[0].title, "Grace");
    assert!(shown[0].body.starts_with("Subject 2"));
}

#[test]
fn the_sender_only_content_keeps_subjects_and_text_out() {
    let (mut app, mut person) = (start(), WILLING);
    rules(&mut app, serde_json::json!({"content": "sender"}));
    let one = alerted(&mut app, &mut person, serde_json::json!({"messages": [1]}));
    assert_eq!(
        (one[0].title.as_str(), one[0].body.as_str()),
        ("Grace", "Sent you a message")
    );
    let many = alerted(
        &mut app,
        &mut person,
        serde_json::json!({"messages": [1, 2, 9]}),
    );
    assert_eq!(many[0].title, "3 new messages");
    assert_eq!(many[0].body, "Ada\nGrace");
}

#[test]
fn settings_that_fail_to_load_or_save_say_so_and_change_nothing() {
    let mut app = start();
    app.press("role:radio[Important contacts and people]")
        .unwrap();
    app.wait_for("role:button[Try again]").unwrap();
    app.press("role:button[Try again] >> nth=0").unwrap();
    app.wait_for(BOSS).unwrap();
    app.press(&format!("role:button[Remove {BOSS}]")).unwrap();
    app.wait_for("Couldn’t save the alert settings").unwrap();
    assert!(app.shows(BOSS));
}
