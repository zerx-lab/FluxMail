//! The usage report over days, and the account's settings, with a scripted
//! service.

use std::{
    cell::RefCell,
    future::ready,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::Bytes;
use nsh_core::platform::{Idiom, Os};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::pages;

const HOUR: Duration = Duration::from_secs(60 * 60);
/// 22:00 in UTC+8, whose days the service counts.
const START: Duration = Duration::from_secs(1_893_456_000 + 14 * 60 * 60);
const SWITCH: &str = "role:switch[Send anonymous usage statistics]";
const TO_REGISTER: &str = "role:button[New here? Create account]";
const CHANGE_EMAIL: &str = "role:button[Change email address]";
const CHANGE_PASSWORD: &str = "role:button[Change password]";

#[derive(Default)]
struct Service {
    reports: RefCell<Vec<Usage>>,
    account: RefCell<Option<Credentials>>,
    signed_in: RefCell<bool>,
    copy: RefCell<SharedCopy>,
    writes: RefCell<usize>,
}

struct Scripted(Rc<Service>, Signal<Vec<String>>);

impl CloudSource for Scripted {
    fn report(&self, usage: Usage) -> BoxFuture<Result<(), CloudFailure>> {
        let mut reports = self.0.reports.borrow_mut();
        // The first one is lost on the way.
        let result = if reports.is_empty() {
            Err(CloudFailure::Unreachable)
        } else {
            Ok(())
        };
        reports.push(usage);
        let mut ids: Vec<_> = reports.iter().map(|usage| &usage.install_id).collect();
        ids.dedup();
        self.1.set(vec![format!(
            "{} reports, {} ids",
            reports.len(),
            ids.len()
        )]);
        Box::pin(ready(result))
    }

    fn account(&self) -> BoxFuture<Result<Option<CloudAccount>, CloudFailure>> {
        let account = self.0.account.borrow();
        let email = account
            .as_ref()
            .filter(|_| *self.0.signed_in.borrow())
            .map(|account| CloudAccount {
                id: "ada".to_owned(),
                email: account.email.clone(),
            });
        Box::pin(ready(Ok(email)))
    }

    fn enter(&self, entry: Entry, credentials: Credentials) -> BoxFuture<Result<(), CloudFailure>> {
        let mut account = self.0.account.borrow_mut();
        let result = match entry {
            Entry::SignIn if account.as_ref() == Some(&credentials) => Ok(()),
            Entry::SignIn => Err(CloudFailure::Refused),
            Entry::Register => {
                *account = Some(credentials);
                Ok(())
            }
        };
        if result.is_ok() {
            *self.0.signed_in.borrow_mut() = true;
        }
        Box::pin(ready(result))
    }

    fn sign_out(&self) -> BoxFuture<Result<(), CloudFailure>> {
        *self.0.signed_in.borrow_mut() = false;
        Box::pin(ready(Ok(())))
    }

    fn change_password(
        &self,
        current: String,
        next: String,
    ) -> BoxFuture<Result<(), CloudFailure>> {
        let mut account = self.0.account.borrow_mut();
        let result = match account.as_mut() {
            Some(account) if account.password == current => {
                account.password = next;
                Ok(())
            }
            _ => Err(CloudFailure::Password),
        };
        Box::pin(ready(result))
    }

    fn change_email(&self, password: String, email: String) -> BoxFuture<Result<(), CloudFailure>> {
        let mut account = self.0.account.borrow_mut();
        let result = match account.as_mut() {
            Some(account) if account.password == password => {
                account.email = email;
                Ok(())
            }
            _ => Err(CloudFailure::Email),
        };
        Box::pin(ready(result))
    }

    fn settings(&self, known: Option<String>) -> BoxFuture<Result<SharedCopy, CloudFailure>> {
        let mut copy = self.0.copy.borrow().clone();
        if copy.revision.is_some() && copy.revision == known {
            copy.data = None;
        }
        Box::pin(ready(Ok(copy)))
    }

    fn set_settings(
        &self,
        base: Option<String>,
        data: Bytes,
    ) -> BoxFuture<Result<Option<String>, CloudFailure>> {
        let mut writes = self.0.writes.borrow_mut();
        *writes += 1;
        let mut copy = self.0.copy.borrow_mut();
        // Another device is faster than the first write.
        if *writes == 1 {
            *copy = shared_by_another_device();
        }
        if copy.revision != base {
            return Box::pin(ready(Ok(None)));
        }
        let revision = Some(format!("write {writes}"));
        let text = String::from_utf8(data.0.clone()).unwrap();
        self.1.set(vec![format!(
            "copy bob {}, future {}",
            text.contains("bob@example.org"),
            text.contains("from_the_future"),
        )]);
        *copy = SharedCopy {
            revision: revision.clone(),
            data: Some(data),
        };
        Box::pin(ready(Ok(revision)))
    }

    fn delete_settings(&self) -> BoxFuture<Result<(), CloudFailure>> {
        self.0.copy.take();
        self.1.set(vec!["copy none".to_owned()]);
        Box::pin(ready(Ok(())))
    }
}

fn shared_by_another_device() -> SharedCopy {
    let item = |kind: &str, account: &str, value: serde_json::Value| serde_json::json!({ "kind": kind, "account": account, "name": "", "value": value });
    let copy = serde_json::json!({
        "format": 1,
        "items": [
            item("account", "bob@example.org", serde_json::Value::Null),
            item("name", "bob@example.org", "Bob".into()),
            item("from_the_future", "", 1.into()),
        ]
    });
    SharedCopy {
        revision: Some("another device".to_owned()),
        data: Some(Bytes(serde_json::to_vec(&copy).unwrap())),
    }
}

#[component]
fn Settings() -> impl IntoElement {
    let log = signal(vec!["no reports".to_owned()]);
    provide_context(Store::start(crate::backend::open_ephemeral));
    let prefs = Preferences::load();
    provide_context(prefs);
    provide_context(crate::extensions::Extensions::new());
    crate::ui::provide_today();
    provide_context(Cloud::start(Rc::new(Scripted(Rc::default(), log)), prefs));
    view()
        .flex_1()
        .child(text(move || log.get().join("")))
        .child(pages::cloud_settings_surface())
        .child(pages::about_settings_surface())
}

/// The whole app, with a service.
#[component]
fn WholeApp() -> impl IntoElement {
    let source: Rc<dyn CloudSource> = Rc::new(Scripted(Rc::default(), signal(Vec::new())));
    provide_context(source);
    crate::app_shell(crate::backend::open_ephemeral, None, None)
}

/// The settings with a mail engine of their own, signed in to an account.
#[component]
fn Sharing() -> impl IntoElement {
    let log = signal(vec!["copy none".to_owned()]);
    let store = Store::start(crate::backend::open_ephemeral);
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    provide_context(crate::extensions::Extensions::new());
    crate::ui::provide_today();
    let service = Rc::new(Service::default());
    service.account.replace(Some(Credentials {
        email: "ada@example.org".to_owned(),
        password: "correct horse".to_owned(),
    }));
    service.signed_in.replace(true);
    provide_context(Cloud::start(
        Rc::new(Scripted(Rc::clone(&service), log)),
        prefs,
    ));
    view()
        .flex_1()
        .child(text(move || log.get().join("")))
        .child(text(move || {
            let accounts = store.accounts();
            let names: Vec<_> = accounts
                .iter()
                .map(|account| account.display_name.as_str())
                .collect();
            format!("here {}.", names.join(", "))
        }))
        .child(
            crate::ui::button(crate::ui::Variant::Outline, "Delete elsewhere").on_press(
                move || {
                    service.copy.take();
                },
            ),
        )
        .child(pages::cloud_settings_surface())
}

fn start() -> Headless {
    start_root(Root::of::<Settings>())
}

fn start_root(root: Root) -> Headless {
    Headless::start(EngineConfig {
        clock: Clock::manual(SystemTime::UNIX_EPOCH + START),
        ..EngineConfig::new(root.translations(crate::i18n::translations()))
    })
    .unwrap()
}

fn start_app(os: Os, idiom: Idiom) -> Headless {
    let mut config = EngineConfig::new(crate::configure_root(Root::of::<WholeApp>()));
    if idiom == Idiom::Desktop {
        config.viewport = Size::new(px(1200.0), px(900.0));
    }
    config.environment.os = os;
    config.environment.idiom = idiom;
    Headless::start(config).unwrap()
}

#[test]
fn a_desktop_has_the_account_with_the_mail_accounts_and_the_report_in_about() {
    const FLUXMAIL: &str = "id:settings-accounts >> role:button[FluxMail account]";
    let mut app = start_app(Os::MacOs, Idiom::Desktop);
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for(FLUXMAIL).unwrap();
    assert!(!app.screen().matches("role:tab[FluxMail account]").unwrap());

    app.press(FLUXMAIL).unwrap();
    app.wait_for(TO_REGISTER).unwrap();
    assert!(app.screen().selected("role:tab[Accounts]").unwrap());
    assert!(app.screen().selected(FLUXMAIL).unwrap());
    assert!(!app.screen().matches(SWITCH).unwrap());

    app.press("role:tab[About]").unwrap();
    app.wait_for(SWITCH).unwrap();
}

#[test]
fn a_phone_goes_back_from_the_account_to_the_mail_accounts() {
    const FLUXMAIL: &str = "role:button[FluxMail account]";
    let mut app = start_app(Os::Android, Idiom::Phone);
    app.wait_for("role:button[Settings]").unwrap();
    app.press("role:button[Settings]").unwrap();
    app.wait_for("Accent color").unwrap();
    app.back().unwrap();
    app.wait_for("role:button[Accounts]").unwrap();
    assert!(!app.screen().matches(FLUXMAIL).unwrap());

    app.press("role:button[Accounts]").unwrap();
    app.wait_for(FLUXMAIL).unwrap();
    app.press(FLUXMAIL).unwrap();
    app.wait_for(TO_REGISTER).unwrap();
    app.back().unwrap();
    app.wait_for_gone(TO_REGISTER, Duration::from_secs(5))
        .unwrap();
    app.wait_for("role:button[Add account]").unwrap();
}

#[test]
fn an_install_reports_once_a_day_and_is_forgotten_when_turned_off() {
    let mut app = start();
    app.wait_for("no reports").unwrap();
    app.run_for(Duration::from_secs(60)).unwrap();
    assert!(app.shows("1 reports, 1 ids"));
    // A lost report is sent again.
    app.run_for(HOUR).unwrap();
    assert!(app.shows("2 reports, 1 ids"));
    // Past midnight the next one is due, and only that one.
    app.run_for(HOUR * 3).unwrap();
    assert!(app.shows("3 reports, 1 ids"));

    app.press(SWITCH).unwrap();
    app.run_for(HOUR * 2).unwrap();
    assert!(app.shows("3 reports, 1 ids"));
    app.press(SWITCH).unwrap();
    app.run_for(HOUR * 2).unwrap();
    assert!(app.shows("4 reports, 2 ids"));
}

#[test]
fn settings_are_shared_on_request_and_account_by_account() {
    const SYNC: &str = "role:switch[Sync mail settings]";
    const BOB: &str = "role:switch[bob@example.org]";
    let mut app = start_root(Root::of::<Sharing>());
    app.wait_for(SYNC).unwrap();
    assert!(app.shows("copy none"));

    // The first write loses to another device, whose copy is merged then:
    // this one has nothing to add to it.
    app.press(SYNC).unwrap();
    app.wait_for("From another device").unwrap();
    assert!(app.shows("copy none"));
    assert!(app.shows("here ."));

    app.press("role:button[Add bob@example.org to this device]")
        .unwrap();
    app.wait_for("here Bob.").unwrap();
    app.wait_for_gone("From another device", Duration::from_secs(5))
        .unwrap();
    app.wait_for(BOB).unwrap();

    // Not shared, he leaves the copy but not the device.
    app.press(BOB).unwrap();
    app.wait_for("copy bob false, future true").unwrap();
    assert!(app.shows("here Bob."));

    app.press("role:button[Delete elsewhere]").unwrap();
    app.press("role:button[Sync now]").unwrap();
    app.wait_for("The synced settings were deleted on another device. Sync is off.")
        .unwrap();
    assert!(!app.shows("role:button[Sync now]"));
}

#[test]
fn a_person_changes_the_email_address() {
    let mut app = start_root(Root::of::<Sharing>());
    const PASSWORD: &str = "label:FluxMail password";
    let save = format!("role:dialog >> {CHANGE_EMAIL}");
    app.wait_for(CHANGE_EMAIL).unwrap();
    app.press(CHANGE_EMAIL).unwrap();
    app.wait_for("label:New email address").unwrap();
    assert!(!app.screen().enabled(&save).unwrap());
    app.type_text("label:New email address", "lovelace@example.org")
        .unwrap();
    app.type_text(PASSWORD, "wrong").unwrap();
    app.press(&save).unwrap();
    app.wait_for("The password is wrong, or the new email address isn’t valid.")
        .unwrap();

    // What was typed is not lost to Escape.
    app.on_dialog(|_| nsh_testing::DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("Escape").unwrap();
    app.wait_for("label:New email address").unwrap();

    app.clear(PASSWORD).unwrap();
    app.type_text(PASSWORD, "correct horse").unwrap();
    app.press(&save).unwrap();
    app.wait_for_gone("label:New email address", Duration::from_secs(5))
        .unwrap();
    app.wait_for("lovelace@example.org").unwrap();
}

#[test]
fn a_person_registers_changes_the_password_and_signs_in_again() {
    let mut app = start();
    app.wait_for("role:button[Sign in]").unwrap();
    assert!(!app.screen().enabled("role:button[Sign in]").unwrap());
    let fill = |app: &mut Headless, label: &str, text: &str| {
        let field = format!("label:{label}");
        app.clear(&field).unwrap();
        app.type_text(&field, text).unwrap();
    };
    fill(&mut app, "Email address", " ada@example.org ");
    // Return goes on to the password.
    app.submit("label:Email address").unwrap();
    app.press_key("x").unwrap();
    assert_eq!(
        app.screen().input_text("label:FluxMail password").unwrap(),
        Some("x")
    );
    fill(&mut app, "FluxMail password", "correct horse");
    app.press("role:button[Sign in]").unwrap();
    app.wait_for("The email address or password is wrong.")
        .unwrap();
    // Turning to the other form keeps what was typed, not the refusal.
    app.press(TO_REGISTER).unwrap();
    assert!(!app.shows("The email address or password is wrong."));
    app.press("role:button[Create account]").unwrap();
    app.wait_for("ada@example.org").unwrap();

    let save = format!("role:dialog >> {CHANGE_PASSWORD}");
    app.press(CHANGE_PASSWORD).unwrap();
    app.wait_for("label:Current password").unwrap();
    fill(&mut app, "Current password", "wrong");
    fill(&mut app, "New password", "battery staple");
    app.press(&save).unwrap();
    app.wait_for("The current password is wrong, or the new one is shorter than 10 characters.")
        .unwrap();
    fill(&mut app, "Current password", "correct horse");
    app.press(&save).unwrap();
    app.wait_for("Password changed. Other devices are signed out.")
        .unwrap();

    app.press("role:button[Sign out]").unwrap();
    app.wait_for(TO_REGISTER).unwrap();
    fill(&mut app, "Email address", "ada@example.org");
    fill(&mut app, "FluxMail password", "battery staple");
    app.press("role:button[Sign in]").unwrap();
    app.wait_for("role:button[Sign out]").unwrap();
}
