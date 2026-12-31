use std::mem;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use fluxmail_proto::{Event, FailureKind, SyncState};

use super::{Pending, Resend, Worker};
use crate::driver::{Between, Driver, Listen, Reply, Request, Scope, Serve};
use crate::shared::{Ctx, Shared, Signals};
use crate::testing::{Fixture, manual_sync};
use crate::{Error, RemoteError, RemoteErrorKind};

/// A driver whose server says something the person must read during each
/// call it serves.
struct Alerting {
    alerts: Vec<String>,
    next: Vec<String>,
    incomplete: bool,
    sync_error: Option<RemoteError>,
}

impl Serve for Alerting {
    fn serve(&mut self, _: &Ctx<'_>, _: &Request) -> Result<Reply, Error> {
        self.alerts.append(&mut self.next);
        Ok(Reply::Done)
    }
}

impl Driver for Alerting {
    fn sync(&mut self, _: &Ctx<'_>, _: &Scope, _: &mut Between<'_>) -> Result<(), Error> {
        self.sync_error
            .take()
            .map_or(Ok(()), |error| Err(error.into()))
    }

    fn listener(&self) -> Option<Listen> {
        None
    }

    fn take_alerts(&mut self) -> Vec<String> {
        mem::take(&mut self.alerts)
    }

    fn take_incomplete(&mut self) -> bool {
        mem::take(&mut self.incomplete)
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
fn mail_the_server_fails_to_provide_is_announced_once() {
    let fx = Fixture::new();
    let account = fx.account("user@example.com").id;
    let shared = Arc::new(Shared::new(fx.services(), manual_sync(10)));
    let events = shared.subscribe();
    let signals = Arc::new(Signals::default());
    let ctx = Ctx {
        shared: &shared,
        account,
        signals: &signals,
    };
    let mut driver = Alerting {
        alerts: Vec::new(),
        next: Vec::new(),
        incomplete: true,
        sync_error: None,
    };

    super::announce_alerts(&ctx, &mut driver);
    assert_eq!(
        events.try_recv().unwrap(),
        Event::MailIncomplete { account }
    );
    super::announce_alerts(&ctx, &mut driver);
    assert!(events.try_recv().is_err());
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
        driver: Some(super::test_connection(
            &shared,
            account,
            Box::new(Alerting {
                alerts: vec![
                    "Mailbox moves tonight".to_owned(),
                    "Password expires".to_owned(),
                ],
                next: vec!["Over quota".to_owned()],
                incomplete: false,
                sync_error: None,
            }),
        )),
        pending: Pending::default(),
        rounds: 0,
        failed: false,
        failures: 0,
        transient_limits: 0,
        next_poll: None,
        next_inbox_poll: None,
        quota_retry: None,
        resend: Resend::default(),
        refetch: Resend::default(),
        refiling: crate::engine::senders::Refiling::default(),
        listener: None,
        index_due: false,
    };

    worker
        .attempt(&Scope::Full {
            flag_check: false,
            force_fetch: false,
        })
        .unwrap();
    assert_eq!(
        alerts(&events, account),
        ["Mailbox moves tonight", "Password expires"]
    );

    worker
        .attempt(&Scope::Full {
            flag_check: false,
            force_fetch: false,
        })
        .unwrap();
    assert!(alerts(&events, account).is_empty());

    worker.answer(&Request::Quota).unwrap();
    assert_eq!(alerts(&events, account), ["Over quota"]);
}

#[test]
fn a_rate_limit_silences_an_account_for_a_day_at_most() {
    let limited = RemoteError::new(RemoteErrorKind::RateLimited, "test: come back never")
        .with_retry_after(Duration::MAX);
    assert_eq!(
        super::quota_delay(&crate::Error::Remote(limited)),
        Some(Duration::from_secs(24 * 60 * 60))
    );
}

#[test]
fn quota_delays_keep_foreground_requests_available_and_only_server_limits_surface() {
    for kind in [RemoteErrorKind::Paced, RemoteErrorKind::RateLimited] {
        let fx = Fixture::new();
        let account = fx.account("user@example.com").id;
        let shared = Arc::new(Shared::new(fx.services(), manual_sync(10)));
        let events = shared.subscribe();
        let signals = Arc::new(Signals::default());
        let (_send, inbox) = mpsc::channel();
        let wait = Duration::from_secs(60);
        let mut worker = Worker {
            ctx: Ctx {
                shared: &shared,
                account,
                signals: &signals,
            },
            shared: &shared,
            signals: &signals,
            inbox: &inbox,
            driver: Some(super::test_connection(
                &shared,
                account,
                Box::new(Alerting {
                    alerts: Vec::new(),
                    next: Vec::new(),
                    incomplete: false,
                    sync_error: Some(
                        RemoteError::new(kind, "test quota delay").with_retry_after(wait),
                    ),
                }),
            )),
            pending: Pending::default(),
            rounds: 0,
            failed: false,
            failures: 0,
            transient_limits: 0,
            next_poll: None,
            next_inbox_poll: None,
            quota_retry: None,
            resend: Resend::default(),
            refetch: Resend::default(),
            refiling: crate::engine::senders::Refiling::default(),
            listener: None,
            index_due: false,
        };

        worker.work(&Scope::Only(Vec::new()));
        assert!(worker.quota_retry.is_some_and(|at| at > super::now()));
        assert!(matches!(worker.answer(&Request::Quota), Ok(Reply::Done)));

        if kind == RemoteErrorKind::Paced {
            assert!(events.try_recv().is_err());
        } else {
            let Event::SyncStateChanged(sync) = events.try_recv().unwrap() else {
                panic!("expected sync state change");
            };
            let SyncState::Failed(failure) = sync.state else {
                panic!("expected server rate limit");
            };
            assert_eq!(failure.kind, FailureKind::RateLimited);
            assert!(sync.retry_at.is_some());
        }
    }
}

#[test]
fn brief_server_rate_limits_retry_silently_before_surfacing() {
    struct RepeatingLimit {
        remaining: u32,
        wait: Duration,
    }
    impl Serve for RepeatingLimit {
        fn serve(&mut self, _: &Ctx<'_>, _: &Request) -> Result<Reply, Error> {
            Ok(Reply::Done)
        }
    }
    impl Driver for RepeatingLimit {
        fn sync(&mut self, _: &Ctx<'_>, _: &Scope, _: &mut Between<'_>) -> Result<(), Error> {
            if let Some(left) = self.remaining.checked_sub(1) {
                self.remaining = left;
                return Err(RemoteError::new(
                    RemoteErrorKind::RateLimited,
                    "too many concurrent requests",
                )
                .with_retry_after(self.wait)
                .into());
            }
            Ok(())
        }
        fn listener(&self) -> Option<Listen> {
            None
        }
        fn hang_up(&mut self) {}
    }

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
        driver: Some(super::test_connection(
            &shared,
            account,
            Box::new(RepeatingLimit {
                remaining: super::SILENT_RATE_LIMIT_ATTEMPTS + 1,
                wait: Duration::from_secs(2),
            }),
        )),
        pending: Pending::default(),
        rounds: 0,
        failed: false,
        failures: 0,
        transient_limits: 0,
        next_poll: None,
        next_inbox_poll: None,
        quota_retry: None,
        resend: Resend::default(),
        refetch: Resend::default(),
        refiling: crate::engine::senders::Refiling::default(),
        listener: None,
        index_due: false,
    };

    for _ in 0..super::SILENT_RATE_LIMIT_ATTEMPTS {
        worker.work(&Scope::Only(Vec::new()));
        assert!(worker.quota_retry.is_some());
        assert!(events.try_recv().is_err());
    }

    worker.work(&Scope::Only(Vec::new()));
    let Event::SyncStateChanged(sync) = events.try_recv().unwrap() else {
        panic!("expected sync failure after repeated rate limits");
    };
    let SyncState::Failed(failure) = sync.state else {
        panic!("expected rate limited failure");
    };
    assert_eq!(failure.kind, FailureKind::RateLimited);

    // Once a round succeeds, the transient allowance resets.
    worker.work(&Scope::Only(Vec::new()));
    assert_eq!(worker.transient_limits, 0);
}
