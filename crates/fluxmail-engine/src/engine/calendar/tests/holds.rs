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
fn default_jmap_evidence_limits_calendar_holds_and_decisions_to_the_actual_mailbox() {
    use crate::testing::open_jmap_mailbox;
    let (fx, engine) = engine();
    let mut db = fx.storage.clone();
    let mut proposal = offer(&fx);
    let id = proposal.account;
    let original = open_jmap_mailbox(&mut db, id, None, Some("A"));
    proposal.mailbox = original.mailbox_fingerprint();
    // An older client only saved "default". There is no evidence that
    // the previous reservation belongs to A, nor that it blocks this time.
    assert!(
        db.change_calendar_hold(fx.clock.now(), None, Some(&proposal))
            .unwrap()
    );
    assert!(held(&engine).is_empty());
    add(&engine, &proposal).unwrap();
    let a = held(&engine).into_iter().next().unwrap();
    assert_eq!(a.mailbox, proposal.mailbox);
    let release = |expected| {
        engine.execute(Command::ReleaseCalendarTimes {
            expected: Box::new(expected),
        })
    };
    open_jmap_mailbox(&mut db, id, Some("B"), Some("B"));
    assert!(held(&engine).is_empty());
    let current = open_jmap_mailbox(&mut db, id, None, Some("C"));
    assert_eq!(current.mailbox_fingerprint(), proposal.mailbox);
    assert!(
        held(&engine).is_empty(),
        "the new default inherited A's schedule"
    );
    assert!(matches!(release(a.clone()), Err(Error::CalendarChanged)));
    add(&engine, &proposal).unwrap();
    let c = held(&engine).into_iter().next().unwrap();
    assert_ne!(a.id, c.id);

    let named = open_jmap_mailbox(&mut db, id, Some("A"), None);
    let back = held(&engine).into_iter().next().unwrap();
    assert_eq!(back.id, a.id);
    assert_eq!(back.mailbox, named.mailbox_fingerprint());
    assert!(matches!(release(c.clone()), Err(Error::CalendarChanged)));
    assert!(matches!(release(a.clone()), Err(Error::CalendarChanged)));
    open_jmap_mailbox(&mut db, id, None, None);
    assert!(held(&engine).is_empty());
    assert!(matches!(
        add(&engine, &proposal),
        Err(Error::CalendarChanged)
    ));
    open_jmap_mailbox(&mut db, id, None, Some("A"));
    assert_eq!(held(&engine), vec![a.clone()]);
    engine
        .execute(Command::ChooseCalendarTime {
            expected: Box::new(a.clone()),
            start: a.slots.first().unwrap().start,
            zone: "UTC".to_owned(),
        })
        .unwrap();
    let updated = held(&engine).into_iter().next().unwrap();
    assert_eq!(updated.slots.len(), 1);
    assert!(matches!(release(a), Err(Error::CalendarChanged)));
    release(updated).unwrap();
    open_jmap_mailbox(&mut db, id, Some("C"), Some("C"));
    let last = held(&engine).into_iter().next().unwrap();
    assert_eq!(last.id, c.id);
    release(last).unwrap();
    assert!(held(&engine).is_empty());
    assert_eq!(db.calendar_holds(fx.clock.now()).unwrap().len(), 1);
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

#[test]
fn review_probe_keep_reserved_padding_after_decision() {
    let (fx, app) = engine();
    let now = fx.clock.now();
    let mut slots = offer(&fx);
    slots.slots = vec![
        CalendarSlot {
            start: now + 3600,
            end: now + 7200,
            before: 0,
            after: 1800,
        },
        CalendarSlot {
            start: now + 36 * 3600,
            end: now + 37 * 3600,
            before: 0,
            after: 1800,
        },
    ];
    add(&app, &slots).unwrap();
    let expected = held(&app).into_iter().next().unwrap();
    app.execute(Command::ChooseCalendarTime {
        expected: Box::new(expected),
        start: now + 3600,
        zone: "UTC".into(),
    })
    .unwrap();
    let selected = held(&app).into_iter().next().unwrap();
    fx.clock.set(now + 7200 + 300);
    assert!(
        selected
            .slots
            .first()
            .unwrap()
            .overlaps(now + 7500, now + 7800)
    );
    assert_eq!(
        held(&app).len(),
        1,
        "hold absent at +5 min though +30 min buffer was requested, deadline={}",
        selected.expires - now
    );
    assert_eq!(selected.expires, now + 9000);
    fx.clock.set(now + 8999);
    assert_eq!(held(&app), vec![selected]);
    fx.clock.set(now + 9000);
    assert!(held(&app).is_empty());
}

#[test]
fn expiry_covers_the_longest_gap_but_never_extends_the_chosen_deadline() {
    let (fx, app) = engine();
    let now = fx.clock.now();
    let mut offer = offer(&fx);
    offer.slots = vec![
        CalendarSlot {
            start: now + 900,
            end: now + 1800,
            before: 0,
            after: 1800,
        },
        CalendarSlot {
            start: now + 1800,
            end: now + 2700,
            before: 0,
            after: 0,
        },
    ];
    offer.expires = now + 3601;
    assert!(matches!(add(&app, &offer), Err(Error::CalendarChanged)));
    offer.expires = now + 3300;
    add(&app, &offer).unwrap();
    let expected = held(&app).pop().unwrap();
    app.execute(Command::ChooseCalendarTime {
        expected: Box::new(expected),
        start: now + 900,
        zone: "UTC".into(),
    })
    .unwrap();
    assert_eq!(held(&app).pop().unwrap().expires, offer.expires);
    fx.clock.set(offer.expires);
    assert!(held(&app).is_empty());
}

#[test]
fn reservations_keep_gaps_and_recheck_a_distant_series_at_local_midnight() {
    let (fx, engine) = engine();
    let mut proposal = offer(&fx);
    let day = 86_400;
    let midnight = (fx.clock.now().div_euclid(day) + 3) * day;
    let shanghai = midnight - 8 * 3600;
    let slot = |start| CalendarSlot {
        start,
        end: start + 1800,
        before: 300,
        after: 300,
    };
    let near = slot(shanghai - 7200);
    let later = slot(shanghai - 2100);
    let far = slot(shanghai + 364 * day - 2100);
    proposal.slots = vec![near, later, far];
    let meeting = CalendarEventDraft {
        transparent: None,
        id: None,
        recurrence_id: None,
        calendar: local_calendar(&engine),
        summary: "Between alternatives".into(),
        description: None,
        location: None,
        start: at(near.span().1),
        end: Some(at(later.span().0)),
        recurrence: None,
        exdates: vec![],
        overrides: vec![],
        reminders: vec![],
        attendees: vec![],
        message: None,
    };
    for draft in [
        meeting.clone(),
        CalendarEventDraft {
            summary: "Weekly closure".into(),
            start: EventTime {
                all_day: true,
                ..at(midnight)
            },
            end: None,
            recurrence: Some("FREQ=WEEKLY;COUNT=53".into()),
            ..meeting
        },
    ] {
        engine
            .execute(Command::SaveCalendarEvent { draft })
            .unwrap();
    }
    for slot in [later, far] {
        let mut overlap = proposal.clone();
        overlap
            .slots
            .iter_mut()
            .find(|time| **time == slot)
            .unwrap()
            .after += 1;
        assert!(matches!(
            add(&engine, &overlap),
            Err(Error::CalendarChanged)
        ));
    }
    assert!(held(&engine).is_empty());
    add(&engine, &proposal).unwrap();
    assert_eq!(held(&engine).first().unwrap().slots, proposal.slots);
}
