use std::mem;
use std::sync::{Arc, mpsc};

use fluxmail_proto::Event;

use super::{Pending, Worker};
use crate::Error;
use crate::driver::{Between, Driver, Listen, Reply, Request, Scope, Serve};
use crate::shared::{Ctx, Shared, Signals};
use crate::testing::{Fixture, manual_sync};

/// A driver whose server says something the person must read during each
/// call it serves.
struct Alerting {
    alerts: Vec<String>,
    next: Vec<String>,
}

impl Serve for Alerting {
    fn serve(&mut self, _: &Ctx<'_>, _: &Request) -> Result<Reply, Error> {
        self.alerts.append(&mut self.next);
        Ok(Reply::Done)
    }
}

impl Driver for Alerting {
    fn sync(&mut self, _: &Ctx<'_>, _: &Scope, _: &mut Between<'_>) -> Result<(), Error> {
        Ok(())
    }

    fn listener(&self) -> Option<Listen> {
        None
    }

    fn take_alerts(&mut self) -> Vec<String> {
        mem::take(&mut self.alerts)
    }

    fn hang_up(&mut self) {}
}

fn alerts(
    events: &async_channel::Receiver<Event>,
    account: fluxmail_proto::AccountId,
) -> Vec<String> {
    let mut found = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::ServerAlert {
            account: from,
            message,
        } = event
        {
            assert_eq!(from, account);
            found.push(message);
        }
    }
    found
}

#[test]
fn what_the_server_says_must_be_shown_is_announced_once_and_in_order() {
    let fx = Fixture::new();
    let account = fx.account("user@example.com").id;
    let shared = Arc::new(Shared::new(fx.services(), manual_sync(10)));
    let events = shared.subscribe();
    let signals = Arc::new(Signals::default());
    let (_send, inbox) = mpsc::channel();
    let mut worker = Worker {
        ctx: Ctx {
            shared: &shared,
            account,
            signals: &signals,
        },
        shared: &shared,
        signals: &signals,
        inbox: &inbox,
        driver: Some(Box::new(Alerting {
            alerts: vec![
                "Mailbox moves tonight".to_owned(),
                "Password expires".to_owned(),
            ],
            next: vec!["Over quota".to_owned()],
        })),
        pending: Pending::default(),
        rounds: 0,
        failed: false,
        failures: 0,
        next_poll: None,
        next_outbox: None,
        listening: false,
        index_due: false,
    };

    worker.attempt(&Scope::Full { flag_check: false }).unwrap();
    assert_eq!(
        alerts(&events, account),
        ["Mailbox moves tonight", "Password expires"]
    );

    worker.attempt(&Scope::Full { flag_check: false }).unwrap();
    assert!(alerts(&events, account).is_empty());

    worker.answer(&Request::Quota).unwrap();
    assert_eq!(alerts(&events, account), ["Over quota"]);
}
