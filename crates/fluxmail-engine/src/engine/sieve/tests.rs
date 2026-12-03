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
