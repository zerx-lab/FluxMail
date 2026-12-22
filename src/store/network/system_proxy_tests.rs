//! "Follow system" says what it found. The app runs over its real engine;
//! only what the system answers is scripted, one answer after the other.

use std::{cell::RefCell, collections::VecDeque, future::ready, rc::Rc, time::Duration};

use async_channel::Receiver;
use fluxmail_proto::{
    EmailAddress, Event, Failure, FailureKind, NewAccount, ProxyKind, ProxyTraffic,
    SystemProxyEntry, SystemProxyProblem, SystemProxySource,
};
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::*,
};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::backend::{Backend, BoxFuture, SharedBackend};

const ADA: &str = "ada@example.org";
const AGAIN: &str = "role:button[Check again]";
const ENTER: &str = "role:button[Enter a proxy]";
const HOST: &str = "label:Proxy host";
const GONE: Duration = Duration::from_secs(5);

type Answer = Result<SystemProxy, Failure>;

struct Scripted {
    engine: SharedBackend,
    answers: RefCell<VecDeque<Answer>>,
}

impl Backend for Scripted {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        if query != Query::SystemProxy {
            return self.engine.request(query);
        }
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("the system's proxy was read more often than expected");
        Box::pin(ready(answer.map(Response::SystemProxy)))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        self.engine.send(command)
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.engine.subscribe()
    }
}

fn open_with(answers: Vec<Answer>) -> BoxFuture<Result<SharedBackend, Failure>> {
    let engine = crate::backend::open_ephemeral();
    Box::pin(async move {
        let engine = engine.await?;
        engine
            .send(Command::AddAccount(NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse(ADA).unwrap(),
            }))
            .await?;
        Ok(Rc::new(Scripted {
            engine,
            answers: RefCell::new(answers.into()),
        }) as SharedBackend)
    })
}

fn entry(traffic: ProxyTraffic, kind: ProxyKind, port: u16) -> SystemProxyEntry {
    SystemProxyEntry {
        traffic,
        kind,
        host: "127.0.0.1".to_owned(),
        port,
    }
}

fn script_only() -> SystemProxy {
    SystemProxy {
        script_ignored: true,
        ..SystemProxy::default()
    }
}

fn problem(problem: SystemProxyProblem) -> SystemProxy {
    SystemProxy {
        problem: Some(problem),
        ..SystemProxy::default()
    }
}

#[component]
fn DesktopApp() -> impl IntoElement {
    crate::app_shell(
        || {
            open_with(vec![
                Ok(SystemProxy {
                    source: SystemProxySource::Settings,
                    proxies: vec![
                        entry(ProxyTraffic::Socks, ProxyKind::Socks5, 6153),
                        entry(ProxyTraffic::Https, ProxyKind::HttpConnect, 6152),
                    ],
                    exceptions: vec!["*.local".to_owned(), "169.254/16".to_owned()],
                    script_ignored: true,
                    ..SystemProxy::default()
                }),
                Ok(SystemProxy {
                    source: SystemProxySource::Environment,
                    proxies: vec![entry(ProxyTraffic::All, ProxyKind::HttpConnect, 7890)],
                    ..SystemProxy::default()
                }),
                Ok(SystemProxy::default()),
                Ok(problem(SystemProxyProblem::Unreadable)),
                Ok(problem(SystemProxyProblem::UnusableVariable(
                    "ALL_PROXY".to_owned(),
                ))),
                Err(Failure::new(FailureKind::Internal, "the engine is busy")),
                Ok(script_only()),
            ])
        },
        None,
        None,
    )
}

#[component]
fn PhoneApp() -> impl IntoElement {
    crate::app_shell(
        || {
            open_with(vec![
                Ok(problem(SystemProxyProblem::Unsupported)),
                Ok(script_only()),
            ])
        },
        None,
        None,
    )
}

fn start(root: Root, os: Os, idiom: Idiom) -> Headless {
    let mut config = EngineConfig::new(crate::configure_root(root));
    if idiom == Idiom::Desktop {
        config.viewport = Size::new(px(1200.0), px(900.0));
    }
    config.environment.os = os;
    config.environment.idiom = idiom;
    Headless::start(config).unwrap()
}

#[test]
fn a_desktop_says_what_it_follows_and_why_it_does_not() -> Result<(), String> {
    let mut app = start(Root::of::<DesktopApp>(), Os::MacOs, Idiom::Desktop);
    app.wait_for("role:tab[Inbox]")?;
    app.press_key("Meta+,")?;
    app.press("role:tab[Network]")?;
    app.wait_for("role:radio[Follow system]")?;
    app.wait_for_gone(AGAIN, GONE)?;
    app.press("role:radio[Follow system]")?;

    app.wait_for("Connecting through SOCKS5 127.0.0.1:6153")?;
    app.wait_for("Found in the system settings.")?;
    app.wait_for("text:/^The system also uses an automatic configuration script/")?;
    app.wait_for("Also set, but not used: HTTP 127.0.0.1:6152")?;
    app.wait_for("Reached directly: *.local, 169.254/16")?;

    app.press(AGAIN)?;
    app.wait_for("Connecting through HTTP 127.0.0.1:7890")?;
    app.wait_for("text:/^Found in the environment variables/")?;
    app.press(AGAIN)?;
    app.wait_for("No proxy is set in the system. FluxMail connects directly.")?;
    app.wait_for_gone(ENTER, GONE)?;
    app.press(AGAIN)?;
    // A failure to read is not taken for "nothing set".
    app.wait_for("text:/^The system’s proxy settings couldn’t be read/")?;
    app.wait_for_gone("text:/^No proxy is set/", GONE)?;
    app.press(AGAIN)?;
    app.wait_for("text:/ALL_PROXY doesn’t name a usable proxy/")?;
    app.press(AGAIN)?;
    app.wait_for("role:alert")?;
    app.press(AGAIN)?;
    app.wait_for("text:/doesn’t run it and connects directly now/")?;
    app.wait_for_gone("role:alert", GONE)?;

    app.press(ENTER)?;
    app.wait_for(HOST)
}

#[test]
fn a_phone_says_that_it_cannot_follow_and_an_account_does_too() -> Result<(), String> {
    let mut app = start(Root::of::<PhoneApp>(), Os::Android, Idiom::Phone);
    app.wait_for("label:Search mail")?;
    app.press("role:button[Back] >> nth=0")?;
    app.press("role:button[Settings]")?;
    app.press("role:button[Network]")?;
    app.press("role:radio[Follow system]")?;
    app.wait_for("text:/^FluxMail can’t read this device’s proxy settings/")?;
    app.press("role:radio[Direct]")?;
    app.wait_for_gone(AGAIN, GONE)?;

    app.press(&format!("role:button[Connection for {ADA}]"))?;
    app.press("role:menuitemradio[Follow system]")?;
    app.wait_for("text:/doesn’t run it and connects directly now/")?;
    app.press(ENTER)?;
    app.wait_for(HOST)
}
