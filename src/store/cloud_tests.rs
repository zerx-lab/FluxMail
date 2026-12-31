//! The usage report over days, and the account's settings, with a scripted
//! service.

use std::{
    cell::RefCell,
    future::ready,
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{Bytes, EmailAddress, GmailSettings, ServerSettings};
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
const GMAIL: &str = "cay@gmail.com";
const SEND: &str = "role:button[Send code]";
/// What the service sends to an account's address, and to a new one.
const CODE: &str = "402913";
const NEW_CODE: &str = "118844";

#[derive(Default)]
struct Service {
    reports: RefCell<Vec<Usage>>,
    account: RefCell<Option<Credentials>>,
    signed_in: RefCell<bool>,
    /// The last code sent, and what for.
    sent: RefCell<Option<(CodeFor, &'static str)>>,
    copy: RefCell<SharedCopy>,
    writes: RefCell<usize>,
    /// The mailboxes kept signed in.
    held: RefCell<Vec<String>>,
}

impl Service {
    fn proves(&self, what: &CodeFor, code: &str) -> Result<(), CloudFailure> {
        match &*self.sent.borrow() {
            Some((sent, right)) if sent == what && *right == code => Ok(()),
            _ => Err(CloudFailure::Code),
        }
    }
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
            Entry::Register { code } => {
                let email = credentials.email.clone();
                let proven = self.0.proves(&CodeFor::Register { email }, &code);
                if proven.is_ok() {
                    *account = Some(credentials);
                }
                proven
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

    fn send_code(&self, what: CodeFor) -> BoxFuture<Result<(), CloudFailure>> {
        let (proven, code) = match &what {
            CodeFor::NewEmail { code, .. } => (self.0.proves(&CodeFor::LeaveEmail, code), NEW_CODE),
            _ => (Ok(()), CODE),
        };
        if proven.is_ok() {
            self.0.sent.replace(Some((what, code)));
        }
        Box::pin(ready(proven))
    }

    fn change_password(&self, code: String, next: String) -> BoxFuture<Result<(), CloudFailure>> {
        let result = self.0.proves(&CodeFor::NewPassword, &code);
        if let (Ok(()), Some(account)) = (result, self.0.account.borrow_mut().as_mut()) {
            account.password = next;
        }
        Box::pin(ready(result))
    }

    fn change_email(&self, email: String, code: String) -> BoxFuture<Result<(), CloudFailure>> {
        let what = CodeFor::NewEmail {
            email: email.clone(),
            code: CODE.to_owned(),
        };
        let result = self.0.proves(&what, &code);
        if let (Ok(()), Some(account)) = (result, self.0.account.borrow_mut().as_mut()) {
            account.email = email;
        }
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

    fn share_mailboxes(&self, _: Option<&[EmailAddress]>) {}

    fn mailboxes(&self) -> BoxFuture<Result<Vec<String>, CloudFailure>> {
        Box::pin(ready(Ok(self.0.held.borrow().clone())))
    }

    fn forget_mailbox(&self, address: &EmailAddress) -> BoxFuture<Result<(), CloudFailure>> {
        self.0
            .held
            .borrow_mut()
            .retain(|held| held != address.as_str());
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
    sharing_page(Service::default())
}

/// [`Sharing`], where another device shares a Gmail account and its sign-in.
#[component]
fn SharingGmail() -> impl IntoElement {
    let copy = serde_json::json!({
        "format": 1,
        "items": [{
            "kind": "account",
            "account": GMAIL,
            "name": "",
            "value": ServerSettings::Gmail(GmailSettings::default()),
        }]
    });
    sharing_page(Service {
        copy: RefCell::new(SharedCopy {
            revision: Some("another device".to_owned()),
            data: Some(Bytes(serde_json::to_vec(&copy).unwrap())),
        }),
        writes: RefCell::new(1),
        held: RefCell::new(vec![GMAIL.to_owned()]),
        ..Service::default()
    })
}

fn sharing_page(service: Service) -> impl IntoElement {
    let log = signal(vec!["copy none".to_owned()]);
    let store = Store::start(crate::backend::open_ephemeral);
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    provide_context(crate::extensions::Extensions::new());
    crate::ui::provide_today();
    let service = Rc::new(service);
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
    app.fast_forward(HOUR).unwrap();
    assert!(app.shows("2 reports, 1 ids"));
    // Cross midnight, then check each following hour separately so
    // fast-forward never combines two due checks into a single tick.
    for _ in 0..3 {
        app.fast_forward(HOUR).unwrap();
        assert!(app.shows("3 reports, 1 ids"));
    }

    app.press(SWITCH).unwrap();
    for _ in 0..2 {
        app.fast_forward(HOUR).unwrap();
        assert!(app.shows("3 reports, 1 ids"));
    }
    app.press(SWITCH).unwrap();
    for _ in 0..2 {
        app.fast_forward(HOUR).unwrap();
        assert!(app.shows("4 reports, 2 ids"));
    }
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
fn a_synced_sign_in_shows_and_goes_with_its_account() {
    const SIGN_OUT: &str = "role:button[Sign out]";
    const SWITCH: &str = "role:switch[cay@gmail.com]";
    const AGAIN: &str = "role:button[Sign in to cay@gmail.com again to sync the sign-in]";
    let answer = |app: &mut Headless, button: &str| {
        let button = button.to_owned();
        app.on_dialog(move |_| nsh_testing::DialogAnswer::Press(button.clone()));
    };
    let mut app = start_root(Root::of::<SharingGmail>());
    app.wait_for("role:switch[Sync mail settings]").unwrap();
    app.press("role:switch[Sync mail settings]").unwrap();
    app.wait_for("role:button[Add cay@gmail.com to this device]")
        .unwrap();
    app.press("role:button[Add cay@gmail.com to this device]")
        .unwrap();
    app.wait_for("Sign-in synced").unwrap();
    assert!(!app.screen().matches(AGAIN).unwrap());

    // Leaving would stop its mail here, which is said first.
    answer(&mut app, "Cancel");
    app.press(SIGN_OUT).unwrap();
    app.run_for(Duration::from_secs(1)).unwrap();
    assert!(app.screen().matches(SIGN_OUT).unwrap());

    // Not shared, its sign-in leaves the service. Shared again, it is not
    // back by itself.
    app.press(SWITCH).unwrap();
    app.wait_for_gone("Sign-in synced", Duration::from_secs(5))
        .unwrap();
    app.wait_for_gone(
        "Turning an account off removes its synced sign-in. Every device then has to sign in to it again.",
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(!app.screen().matches(AGAIN).unwrap());
    app.press(SWITCH).unwrap();
    app.wait_for(AGAIN).unwrap();

    // Nothing depends on the account any more: no question.
    app.press(SIGN_OUT).unwrap();
    app.wait_for(TO_REGISTER).unwrap();
}
#[test]
fn a_person_changes_the_email_address() {
    const CURRENT: &str = "label:Code from current email";
    const NEW: &str = "label:Code from new email";
    const NEXT: &str = "role:button[Next]";
    const WRONG: &str = "The code is wrong or has expired. Check it, or send a new one.";
    let mut app = start_root(Root::of::<Sharing>());
    let save = format!("role:dialog >> {CHANGE_EMAIL}");
    app.wait_for(CHANGE_EMAIL).unwrap();
    app.press(CHANGE_EMAIL).unwrap();
    app.wait_for("We’ll send a verification code to ada@example.org to confirm it’s you.")
        .unwrap();
    assert!(!app.screen().enabled(NEXT).unwrap());
    app.press(SEND).unwrap();
    app.wait_for("Verification code sent to ada@example.org. It works for 10 minutes.")
        .unwrap();
    assert!(!app.screen().enabled("role:button[Resend in 60s]").unwrap());
    app.type_text("label:New email address", " lovelace@example.org ")
        .unwrap();
    app.type_text(CURRENT, "000000").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(WRONG).unwrap();

    // What was typed is not lost to Escape.
    app.on_dialog(|_| nsh_testing::DialogAnswer::Press("Cancel".to_owned()));
    app.press_key("Escape").unwrap();
    app.wait_for("label:New email address").unwrap();

    // Pasted as some mail apps group it.
    app.clear(CURRENT).unwrap();
    app.type_text(CURRENT, "402 913").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("Verification code sent to lovelace@example.org. It works for 10 minutes.")
        .unwrap();
    assert!(!app.screen().enabled(&save).unwrap());

    // A step back keeps what was typed, and the code on its way.
    app.press("role:button[Back]").unwrap();
    app.wait_for(NEXT).unwrap();
    assert_eq!(app.screen().input_text(CURRENT).unwrap(), Some("402 913"));
    app.press(NEXT).unwrap();
    app.wait_for(NEW).unwrap();

    app.type_text(NEW, CODE).unwrap();
    app.press(&save).unwrap();
    app.wait_for(WRONG).unwrap();
    app.clear(NEW).unwrap();
    app.type_text(NEW, NEW_CODE).unwrap();
    app.press(&save).unwrap();
    app.wait_for_gone(NEW, Duration::from_secs(5)).unwrap();
    app.wait_for("lovelace@example.org").unwrap();
}

#[test]
fn another_code_waits_even_when_the_dialog_is_opened_again() {
    let mut app = start_root(Root::of::<Sharing>());
    app.wait_for(CHANGE_PASSWORD).unwrap();
    app.press(CHANGE_PASSWORD).unwrap();
    app.wait_for(SEND).unwrap();
    app.press(SEND).unwrap();
    app.wait_for("role:button[Resend in 60s]").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("role:dialog", Duration::from_secs(5))
        .unwrap();
    app.run_for(Duration::from_secs(20)).unwrap();
    app.press(CHANGE_PASSWORD).unwrap();
    app.wait_for("label:Code from current email").unwrap();
    assert!(!app.screen().matches(SEND).unwrap());
    assert!(!app.screen().matches("role:button[Resend]").unwrap());
    app.run_for(Duration::from_secs(45)).unwrap();
    assert!(app.screen().enabled("role:button[Resend]").unwrap());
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
    const CREATE: &str = "role:button[Create account]";
    assert!(!app.screen().enabled(CREATE).unwrap());
    app.press(SEND).unwrap();
    app.wait_for("role:button[Resend in 60s]").unwrap();
    fill(&mut app, "Verification code", CODE);
    // The code is good for the address it went to, and another can have one.
    fill(&mut app, "Email address", "bob@example.org");
    app.press(CREATE).unwrap();
    app.wait_for("The code is wrong or has expired. Check it, or send a new one.")
        .unwrap();
    assert!(app.screen().enabled(SEND).unwrap());
    fill(&mut app, "Email address", "ada@example.org");
    app.press(CREATE).unwrap();
    app.wait_for(CHANGE_PASSWORD).unwrap();

    let save = format!("role:dialog >> {CHANGE_PASSWORD}");
    app.press(CHANGE_PASSWORD).unwrap();
    app.wait_for(SEND).unwrap();
    app.press(SEND).unwrap();
    fill(&mut app, "Code from current email", "000000");
    fill(&mut app, "New password", "battery staple");
    app.press(&save).unwrap();
    app.wait_for("The code is wrong or has expired. Check it, or send a new one.")
        .unwrap();
    fill(&mut app, "Code from current email", CODE);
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
