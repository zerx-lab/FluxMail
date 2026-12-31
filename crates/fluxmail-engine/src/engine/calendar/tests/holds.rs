use super::*;
use crate::{Storage, testing::settings};
use fluxmail_proto::{CalendarHold, CalendarSlot, EmailAddress, NewAccount};

fn offer(fx: &Fixture) -> CalendarHold {
    let mut db = fx.storage.clone();
    let (account, identity) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    let account = db
        .set_account_settings(account.id, &settings())
        .unwrap()
        .unwrap()
        .0;
    let now = fx.clock.now();
    let slot = |day: i64| CalendarSlot {
        start: now + day * 86_400,
        end: now + day * 86_400 + 1800,
        before: 300,
        after: 300,
    };
    CalendarHold {
        id: 0,
        account: account.id,
        identity: identity.id,
        sender: identity.address,
        mailbox: account.mailbox_fingerprint(),
        label: "Design review".to_owned(),
        expires: now + 86_400,
        slots: vec![slot(1), slot(2), slot(3)],
    }
}

fn add(engine: &Engine, hold: &CalendarHold) -> Result<(), Error> {
    engine.execute(Command::HoldCalendarTimes {
        hold: Box::new(hold.clone()),
        zone: "Asia/Shanghai".to_owned(),
    })
}

fn held(engine: &Engine) -> Vec<CalendarHold> {
    match engine.query(Query::CalendarHolds).unwrap() {
        Response::CalendarHolds(groups) => groups,
        other => panic!("{other:?}"),
    }
}

#[test]
fn local_time_options_survive_restart_and_decline_a_stale_or_conflicting_decision() {
    let (fx, first) = engine();
    let draft = offer(&fx);
    add(&first, &draft).unwrap();
    assert!(matches!(add(&first, &draft), Err(Error::CalendarChanged)));
    assert!(occurrences(&first, fx.clock.now(), fx.clock.now() + 4 * 86_400).is_empty());
    assert!(fx.storage.outbox(None).unwrap().is_empty());
    drop(first);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let held_group = held(&engine).into_iter().next().unwrap();
    assert!(held_group.id > 0);
    assert_eq!(held_group.slots, draft.slots);
    let first = held_group.slots.first().unwrap().start;
    let last = held_group.slots.last().unwrap().start;
    let decide = |start| {
        engine.execute(Command::ChooseCalendarTime {
            expected: Box::new(held_group.clone()),
            start,
            zone: "UTC".to_owned(),
        })
    };
    engine
        .execute(Command::SaveCalendarEvent {
            draft: CalendarEventDraft {
                transparent: None,
                id: None,
                recurrence_id: None,
                calendar: local_calendar(&engine),
                summary: "New booking during preparation".to_owned(),
                description: None,
                location: None,
                start: at(first - 240),
                end: Some(at(first)),
                recurrence: None,
                exdates: vec![],
                overrides: vec![],
                reminders: vec![],
                attendees: vec![],
                message: None,
            },
        })
        .unwrap();
    assert!(matches!(decide(first), Err(Error::CalendarChanged)));
    assert!(matches!(decide(last + 1), Err(Error::CalendarChanged)));
    assert_eq!(held(&engine), vec![held_group.clone()]);
    decide(last).unwrap();
    assert!(matches!(decide(first), Err(Error::CalendarChanged)));
    assert!(matches!(
        engine.execute(Command::ReleaseCalendarTimes {
            expected: Box::new(held_group)
        }),
        Err(Error::CalendarChanged)
    ));
    let kept = held(&engine).into_iter().next().unwrap();
    assert_eq!(kept.slots.len(), 1);
    assert_eq!(kept.slots.first().unwrap().start, last);
    engine
        .execute(Command::ReleaseCalendarTimes {
            expected: Box::new(kept),
        })
        .unwrap();
    assert!(held(&engine).is_empty());
    assert!(fx.storage.outbox(None).unwrap().is_empty());
}

#[test]
fn expired_or_reassigned_time_options_never_authorize_a_draft() {
    let (fx, engine) = engine();
    let mut draft = offer(&fx);
    let valid = draft.clone();
    draft.sender = EmailAddress::parse("other@example.org").unwrap();
    assert!(matches!(add(&engine, &draft), Err(Error::CalendarChanged)));
    draft = valid.clone();
    draft.slots.reverse();
    assert!(matches!(add(&engine, &draft), Err(Error::CalendarChanged)));
    add(&engine, &valid).unwrap();
    let group = held(&engine).into_iter().next().unwrap();
    let mut db = fx.storage.clone();
    db.set_account_settings(
        group.account,
        &fluxmail_proto::ServerSettings::Gmail(Default::default()),
    )
    .unwrap();
    assert!(held(&engine).is_empty());
    db.set_account_settings(group.account, &settings()).unwrap();
    assert_eq!(held(&engine), vec![group.clone()]);
    fx.clock.set(group.expires);
    assert!(held(&engine).is_empty());
    let start = group.slots.last().unwrap().start;
    assert!(matches!(
        engine.execute(Command::ChooseCalendarTime {
            expected: Box::new(group),
            start,
            zone: "UTC".to_owned()
        }),
        Err(Error::CalendarChanged)
    ));
}
