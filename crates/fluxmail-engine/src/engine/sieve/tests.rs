use super::fake::Server;
use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{Engine, Storage};
use fluxmail_proto::{
    Command, Endpoint, Event, Query, Response, Security, ServerSettings, SieveScript,
};

#[test]
fn sieve_changes_publish_authoritative_scripts_and_active_state() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    let mut services = fx.services();
    services.sieve = Box::new(Server::offering(&["fileinto"]));
    let engine = Engine::new(services, manual_sync(10));
    let mut settings = imap_settings();
    settings.sieve = Some(Endpoint {
        host: "sieve.example.com".into(),
        port: 4190,
        security: Security::StartTls,
    });
    fx.storage
        .clone()
        .set_account_settings(account, &ServerSettings::Imap(settings))
        .unwrap();
    let events = engine.subscribe();
    let script = SieveScript {
        name: "rules".into(),
        active: true,
        content: "keep;\r\n".into(),
    };

    engine
        .execute(Command::PutSieveScript {
            account,
            script: script.clone(),
        })
        .unwrap();
    let changed = || -> Vec<SieveScript> {
        std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                Event::SieveScriptsChanged {
                    account: id,
                    scripts,
                } if account == id => Some(scripts),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(changed(), std::slice::from_ref(&script));
    let Response::SieveScripts(listed) = engine.query(Query::SieveScripts { account }).unwrap()
    else {
        panic!("wrong response")
    };
    assert_eq!(listed, std::slice::from_ref(&script));
    assert!(
        engine
            .execute(Command::DeleteSieveScript {
                account,
                name: script.name.clone()
            })
            .is_err()
    );
    engine
        .execute(Command::ActivateSieveScript {
            account,
            name: None,
        })
        .unwrap();
    assert_eq!(
        changed(),
        [SieveScript {
            active: false,
            ..script.clone()
        }]
    );
    engine
        .execute(Command::DeleteSieveScript {
            account,
            name: script.name,
        })
        .unwrap();
    assert!(changed().is_empty());
}

#[test]
fn a_script_the_server_warns_about_is_stored_and_the_warnings_follow_the_new_scripts() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    let server = Server::offering(&["fileinto"]);
    server.warn_about_scripts(&["line 1: redundant keep"]);
    let mut services = fx.services();
    services.sieve = Box::new(server.clone());
    let engine = Engine::new(services, manual_sync(10));
    let mut settings = imap_settings();
    settings.sieve = Some(Endpoint {
        host: "sieve.example.com".into(),
        port: 4190,
        security: Security::StartTls,
    });
    fx.storage
        .clone()
        .set_account_settings(account, &ServerSettings::Imap(settings))
        .unwrap();
    let events = engine.subscribe();
    let script = SieveScript {
        name: "rules".into(),
        active: false,
        content: "keep;\r\n".into(),
    };

    engine
        .execute(Command::PutSieveScript {
            account,
            script: script.clone(),
        })
        .unwrap();

    assert_eq!(server.script("rules").unwrap().content, script.content);
    let seen: Vec<Event> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let changed = seen
        .iter()
        .position(|event| matches!(event, Event::SieveScriptsChanged { .. }))
        .unwrap();
    let warned: Vec<usize> = seen
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            **event
                == Event::SieveWarnings {
                    account,
                    script: "rules".to_owned(),
                    warnings: vec!["line 1: redundant keep".to_owned()],
                }
        })
        .map(|(at, _)| at)
        .collect();
    assert_eq!(warned.len(), 1, "{seen:?}");
    assert!(changed < warned[0], "{seen:?}");
}
