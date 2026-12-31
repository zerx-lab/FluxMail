//! Self-update from the background check to the restart, over the workbench
//! with a scripted source of versions.

use std::{
    cell::{Cell, RefCell},
    future::ready,
    path::PathBuf,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{ComposeId, OutboxKind, SendUndo};
use nsh_core::{
    desktop::DesktopCommand,
    element::desktop::{current_window, window as app_window},
    platform::{Idiom, Os},
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};

use super::*;
use crate::{
    backend::Backend,
    nav::{Nav, SettingsSection},
    pages, ui,
};

const PILL: &str = "role:button[Restart to update]";
const CHECK: &str = "role:button[Check for updates]";
const NOTICE: &str = "Update ready";
const NOTHING_YET: &str = "Log: nothing";
/// Past the first automatic check, which waits for the launch to settle.
const LAUNCHED: Duration = Duration::from_secs(16);
// Move one check interval at a time. The hourly timer must fire, but
// rendering every display frame between checks obscures what is tested.
const HOUR: Duration = Duration::from_secs(60 * 60);

type Found = Result<Option<Release>, UpdateFailure>;

/// What the scripted source answers and was asked.
struct Script {
    support: Support,
    found: RefCell<Found>,
    /// The download waits for `resume` halfway.
    hold: Cell<bool>,
    resume: (Sender<()>, Receiver<()>),
    checks: Cell<usize>,
    refuse_swap: Cell<bool>,
    log: Signal<Vec<String>>,
}

struct Scripted(Rc<Script>);

impl UpdateSource for Scripted {
    fn support(&self) -> BoxFuture<Support> {
        Box::pin(ready(self.0.support))
    }

    fn check(&self) -> BoxFuture<Found> {
        self.0.checks.set(self.0.checks.get() + 1);
        Box::pin(ready(self.0.found.borrow().clone()))
    }

    fn download(
        &self,
        release: Release,
        progress: Box<dyn Fn(u64)>,
    ) -> BoxFuture<Result<PathBuf, UpdateFailure>> {
        let script = Rc::clone(&self.0);
        Box::pin(async move {
            progress(50);
            if script.hold.get() {
                script.resume.1.recv().await.unwrap();
            }
            progress(100);
            Ok(PathBuf::from(release.version))
        })
    }

    fn stage(&self, archive: PathBuf) -> BoxFuture<Result<Swap, UpdateFailure>> {
        let script = Rc::clone(&self.0);
        let swap: Swap = Box::new(move || {
            if script.refuse_swap.get() {
                return Err(UpdateFailure::Install("in use".to_owned()));
            }
            script
                .log
                .update(|log| log.push(format!("installed {}", archive.display())));
            Ok(())
        });
        Box::pin(ready(Ok(swap)))
    }
}

/// Knows no account, and one message being sent where `sending`.
struct Idle {
    events: Receiver<Event>,
    /// The store hears events as long as this lives.
    _sender: Sender<Event>,
    sending: bool,
}

impl Backend for Idle {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        Box::pin(ready(match query {
            Query::Accounts => Ok(Response::Accounts(Vec::new())),
            Query::Mailboxes => Ok(Response::Mailboxes(Vec::new())),
            Query::SyncStates => Ok(Response::SyncStates(Vec::new())),
            Query::Outbox => Ok(Response::Outbox(if self.sending {
                vec![held_send()]
            } else {
                Vec::new()
            })),
            Query::SenderLogos => Ok(Response::SenderLogos(Vec::new())),
            Query::SiteIcons => Ok(Response::SiteIcons(Vec::new())),
            Query::Tags => Ok(Response::Tags(Vec::new())),
            Query::SavedSearches => Ok(Response::SavedSearches(Vec::new())),
            Query::ReplyReminders => Ok(Response::ReplyReminders(Vec::new())),
            Query::PendingOperations => Ok(Response::PendingOperations(Vec::new())),
            Query::SenderPolicies => Ok(Response::SenderPolicies(Default::default())),
            Query::ScreenedSenders => Ok(Response::ScreenedSenders(Vec::new())),
            _ => Err(Failure::new(FailureKind::Unavailable, "not scripted")),
        }))
    }

    fn send(&self, _: Command) -> BoxFuture<Result<(), Failure>> {
        Box::pin(ready(Ok(())))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.events.clone()
    }
}

fn held_send() -> OutboxItem {
    OutboxItem {
        id: OutboxId::new(1),
        compose: ComposeId(1),
        account: AccountId::new(1),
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
        invitation_reply: None,
        accepted: false,
        partial: false,
        undelivered: Vec::new(),
    }
}

fn open(sending: bool) -> BoxFuture<Result<SharedBackend, Failure>> {
    let (sender, events) = async_channel::unbounded();
    let backend: SharedBackend = Rc::new(Idle {
        events,
        _sender: sender,
        sending,
    });
    Box::pin(ready(Ok(backend)))
}

fn version(version: &str) -> Release {
    Release {
        version: version.to_owned(),
        notes: Some("Faster search".to_owned()),
        url: String::new(),
        sha256: None,
        size: Some(100),
    }
}

fn app(support: Support, found: Found, open: Open) -> impl IntoElement {
    let log = signal(Vec::new());
    let script = Rc::new(Script {
        support,
        found: RefCell::new(found),
        hold: Cell::new(false),
        resume: async_channel::unbounded(),
        checks: Cell::new(0),
        refuse_swap: Cell::new(false),
        log,
    });
    let store = Store::start(open);
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);
    ui::provide_today();
    pages::ensure_compose_cache(nav);
    pages::provide_book();
    pages::provide_label_dialogs();
    pages::provide_export_dialog();
    provide_context(Updates::start(
        Rc::new(Scripted(Rc::clone(&script))),
        prefs,
        store.notifications(),
    ));
    let residency = Residency::start(store, prefs, nav);
    provide_context(residency);
    provide_context(MailAlerts::start(store, prefs, nav));

    on_host_event("about", move |_| nav.open_settings(SettingsSection::About));
    on_host_event("quit", move |_| residency.request_quit());
    let source = Rc::clone(&script);
    on_host_event("offer", move |offered| {
        *source.found.borrow_mut() = match offered.as_str() {
            Some("offline") => Err(UpdateFailure::Network("offline".to_owned())),
            Some(name) => Ok(Some(version(name))),
            None => Ok(None),
        };
    });
    let source = Rc::clone(&script);
    on_host_event("hold", move |_| source.hold.set(true));
    let source = Rc::clone(&script);
    on_host_event("resume", move |_| source.resume.0.try_send(()).unwrap());
    let source = Rc::clone(&script);
    on_host_event("refuse", move |_| source.refuse_swap.set(true));
    let source = Rc::clone(&script);
    on_host_event("count", move |_| {
        log.update(|log| log.push(format!("{} checks", source.checks.get())));
    });

    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .content(move || {
            residency.bind_main_window(current_window());
            view()
                .flex_1()
                .child(text(move || match &log.get()[..] {
                    [] => NOTHING_YET.to_owned(),
                    log => format!("Log: {}", log.join(", ")),
                }))
                .child(when(
                    move || store.load() == Load::Ready,
                    pages::workbench_surface,
                ))
                .child(ui::notification_layer(store.notifications(), None))
        })
}

#[component]
fn Newer() -> impl IntoElement {
    app(Support::Full, Ok(Some(version("1.2.0"))), || open(false))
}

#[component]
fn Current() -> impl IntoElement {
    app(Support::Full, Ok(None), || open(false))
}

#[component]
fn Sending() -> impl IntoElement {
    app(Support::Full, Ok(Some(version("1.2.0"))), || open(true))
}

#[component]
fn SystemPackage() -> impl IntoElement {
    app(Support::ReadOnly, Ok(Some(version("1.2.0"))), || {
        open(false)
    })
}

#[component]
fn Development() -> impl IntoElement {
    app(Support::None, Ok(None), || open(false))
}

fn start(root: Root) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(900.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(root.translations(crate::i18n::translations()))
    };
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("id:workbench-titlebar").unwrap();
    app
}

fn tell(app: &mut Headless, name: &str) {
    app.send_host_event(name, nsh_core::JsonValue::Null)
        .unwrap();
}

fn offer(app: &mut Headless, what: &str) {
    app.send_host_event("offer", serde_json::json!(what))
        .unwrap();
}

fn has(app: &Headless, selector: &str) -> bool {
    app.screen().count(selector).unwrap() > 0
}

fn restarts(app: &Headless) -> bool {
    app.screen().commands().iter().any(|(_, command)| {
        matches!(command, nsh_core::Command::Desktop(desktop)
            if matches!(desktop.as_ref(), DesktopCommand::Restart))
    })
}

#[test]
fn a_newer_version_is_fetched_quietly_then_offered_once_and_kept_in_the_title_bar() {
    let mut app = start(Root::of::<Newer>());
    tell(&mut app, "hold");
    assert!(!has(&app, PILL));
    app.run_for(LAUNCHED).unwrap();
    // Halfway through the download the window says nothing.
    assert!(!app.shows(NOTICE));
    assert!(!has(&app, PILL));

    tell(&mut app, "resume");
    app.wait_for(NOTICE).unwrap();
    assert!(app.shows("FluxMail 1.2.0 installs when you quit"));
    app.wait_for(PILL).unwrap();

    // The notice goes, the pill stays; later checks repeat neither.
    app.wait_for_gone(NOTICE, Duration::from_secs(20)).unwrap();
    app.fast_forward(HOUR).unwrap();
    assert!(has(&app, PILL));
    assert!(!app.shows(NOTICE));
    assert!(app.shows(NOTHING_YET));

    app.press(PILL).unwrap();
    app.wait_for("Log: installed 1.2.0").unwrap();
    assert!(restarts(&app));
}

#[test]
fn the_notice_restarts_and_a_refused_install_says_why() {
    let mut app = start(Root::of::<Newer>());
    app.run_for(LAUNCHED).unwrap();
    app.wait_for(NOTICE).unwrap();
    tell(&mut app, "refuse");
    app.press("role:button[Restart]").unwrap();
    app.wait_for("Couldn’t install the update").unwrap();
    app.wait_for_gone(PILL, Duration::from_secs(1)).unwrap();
    assert!(app.shows(NOTHING_YET));
    assert!(!restarts(&app));
}

#[test]
fn quitting_installs_what_is_ready_only_while_updates_are_automatic() {
    let mut app = start(Root::of::<Newer>());
    app.run_for(LAUNCHED).unwrap();
    app.wait_for(PILL).unwrap();
    tell(&mut app, "quit");
    app.wait_for("Log: installed 1.2.0").unwrap();
    assert!(app.quit());

    let mut app = start(Root::of::<Newer>());
    tell(&mut app, "about");
    app.wait_for("Not checked yet").unwrap();
    app.press("role:switch[Update automatically]").unwrap();
    app.fast_forward(HOUR).unwrap();
    assert!(app.shows("Not checked yet"));
    assert!(!has(&app, PILL));

    app.press(CHECK).unwrap();
    app.wait_for("Restart to install FluxMail 1.2.0").unwrap();
    tell(&mut app, "quit");
    assert!(app.quit());
    assert!(app.shows(NOTHING_YET));
}

#[test]
fn the_settings_follow_a_check_to_the_restart() {
    let mut app = start(Root::of::<Newer>());
    tell(&mut app, "hold");
    tell(&mut app, "about");
    app.press(CHECK).unwrap();
    app.wait_for("Downloading 1.2.0 · 50%").unwrap();
    app.wait_for("role:button[Downloading…]").unwrap();
    tell(&mut app, "resume");
    app.wait_for("1.2.0 is ready. Restart to update.").unwrap();
    app.wait_for("Faster search").unwrap();
    // The one in the title bar and the one in the settings.
    assert_eq!(app.screen().count(PILL).unwrap(), 2);
}

#[test]
fn a_check_the_person_asked_for_is_answered_and_a_failed_automatic_one_is_not() {
    let mut app = start(Root::of::<Current>());
    tell(&mut app, "about");
    app.press(CHECK).unwrap();
    app.wait_for("FluxMail is up to date").unwrap();
    app.wait_for("Up to date · Last checked: 12:00 AM").unwrap();

    offer(&mut app, "offline");
    app.wait_for_gone("FluxMail is up to date", Duration::from_secs(20))
        .unwrap();
    app.run_for(LAUNCHED).unwrap();
    app.wait_for("Couldn’t reach the update server.\noffline")
        .unwrap();
    assert!(!app.shows("Couldn’t check for updates"));
    app.press(CHECK).unwrap();
    app.wait_for("Couldn’t check for updates").unwrap();
}

#[test]
fn a_ready_version_outlives_a_failed_check_but_not_its_withdrawal() {
    let mut app = start(Root::of::<Newer>());
    app.run_for(LAUNCHED).unwrap();
    app.wait_for(PILL).unwrap();
    offer(&mut app, "offline");
    app.fast_forward(HOUR).unwrap();
    assert!(has(&app, PILL));
    tell(&mut app, "count");
    app.wait_for("Log: 2 checks").unwrap();

    offer(&mut app, "1.3.0");
    app.fast_forward(HOUR).unwrap();
    app.wait_for("FluxMail 1.3.0 installs when you quit")
        .unwrap();

    app.send_host_event("offer", nsh_core::JsonValue::Null)
        .unwrap();
    app.fast_forward(HOUR).unwrap();
    app.wait_for_gone(PILL, Duration::from_secs(1)).unwrap();
    tell(&mut app, "count");
    app.wait_for("Log: 2 checks, 4 checks").unwrap();
}

#[test]
fn restarting_asks_first_about_a_message_on_its_way() {
    let mut app = start(Root::of::<Sending>());
    app.answer_dialogs_myself();
    app.run_for(LAUNCHED).unwrap();
    app.press(PILL).unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    assert!(has(&app, PILL));
    assert!(app.shows(NOTHING_YET));

    app.press(PILL).unwrap();
    app.run_for(Duration::from_millis(100)).unwrap();
    app.answer_dialog(DialogAnswer::Press("Restart".to_owned()))
        .unwrap();
    app.wait_for("Log: installed 1.2.0").unwrap();
}

#[test]
fn a_system_package_only_points_to_the_download() {
    let mut app = start(Root::of::<SystemPackage>());
    tell(&mut app, "about");
    app.fast_forward(HOUR).unwrap();
    tell(&mut app, "count");
    app.wait_for("Log: 0 checks").unwrap();
    assert!(!has(&app, "role:switch[Update automatically]"));
    app.press(CHECK).unwrap();
    app.wait_for("New version available").unwrap();
    assert!(!has(&app, PILL));
}

#[test]
fn the_palette_offers_updates_only_where_the_app_can_update() {
    for (root, offered) in [
        (Root::of::<Newer>(), true),
        (Root::of::<Development>(), false),
    ] {
        let mut app = start(root);
        app.press_key("mod+k").unwrap();
        app.wait_for("Appearance").unwrap();
        assert_eq!(app.shows("Check for updates"), offered);
    }
}
