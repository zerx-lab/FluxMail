use crate::testing::{Fixture, PASSWORD, imap_settings, manual_sync};
use crate::{
    Credential, Engine, Interrupt, Login, RemoteError, RemoteErrorKind, SieveConnector,
    SieveSession, Storage,
};
use fluxmail_proto::{
    Command, Endpoint, Event, Query, Response, Security, ServerSettings, SieveScript,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Server(Arc<Mutex<BTreeMap<String, SieveScript>>>);

impl SieveConnector for Server {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
        if server.port != 4190 {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("unexpected Sieve port {}", server.port),
            ));
        }
        if login.username != imap_settings().username
            || !matches!(login.credential, Credential::Password(PASSWORD))
        {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "unexpected Sieve credentials",
            ));
        }
        Ok(Box::new(self.clone()))
    }
}

impl SieveSession for Server {
    fn list(&mut self) -> Result<Vec<(String, bool)>, RemoteError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .values()
            .map(|script| (script.name.clone(), script.active))
            .collect())
    }

    fn get(&mut self, name: &str) -> Result<String, RemoteError> {
        Ok(self.0.lock().unwrap().get(name).unwrap().content.clone())
    }

    fn check(&mut self, _: &str) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            "CHECKSCRIPT unavailable",
        ))
    }

    fn put(&mut self, name: &str, content: &str) -> Result<(), RemoteError> {
        let mut scripts = self.0.lock().unwrap();
        let active = scripts.get(name).is_some_and(|script| script.active);
        scripts.insert(
            name.to_owned(),
            SieveScript {
                name: name.into(),
                active,
                content: content.into(),
            },
        );
        Ok(())
    }

    fn delete(&mut self, name: &str) -> Result<(), RemoteError> {
        let mut scripts = self.0.lock().unwrap();
        if scripts.get(name).is_some_and(|script| script.active) {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                "script is active",
            ));
        }
        scripts.remove(name);
        Ok(())
    }

    fn rename(&mut self, _: &str, _: &str) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            "RENAMESCRIPT unavailable",
        ))
    }

    fn activate(&mut self, name: Option<&str>) -> Result<(), RemoteError> {
        for script in self.0.lock().unwrap().values_mut() {
            script.active = name == Some(script.name.as_str());
        }
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn logout(&mut self) {}
}

#[test]
fn sieve_changes_publish_authoritative_scripts_and_active_state() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    let mut services = fx.services();
    services.sieve = Box::new(Server::default());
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
