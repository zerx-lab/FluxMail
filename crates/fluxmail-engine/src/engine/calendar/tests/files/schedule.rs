use super::*;
use crate::Storage;
use fluxmail_proto::{CalendarSchedule, ScheduleSource};

fn query(engine: &Engine, calendar: CalendarId, source: &str, data: &Bytes) -> CalendarSchedule {
    match engine
        .query(Query::CalendarSchedule {
            calendar,
            source: ScheduleSource::Named(source.to_owned()),
            data: data.clone(),
        })
        .unwrap()
    {
        Response::CalendarSchedule(plan) => plan,
        other => panic!("{other:?}"),
    }
}

fn apply(
    engine: &Engine,
    calendar: CalendarId,
    data: &Bytes,
    plan: &CalendarSchedule,
    selected: &[&str],
) -> Result<(), Error> {
    engine.execute(Command::ApplyCalendarSchedule {
        calendar,
        source: ScheduleSource::Named("Rota".to_owned()),
        data: data.clone(),
        revision: plan.revision.clone(),
        selected: selected.iter().map(|uid| (*uid).to_owned()).collect(),
    })
}

fn shift(uid: &str, day: &str) -> String {
    format!(
        "BEGIN:VEVENT\nUID:{uid}\nSUMMARY:Shift\nDTSTART:203001{day}T090000Z\nDTEND:203001{day}T110000Z\nEND:VEVENT"
    )
}

#[test]
fn reissuing_a_rota_only_changes_selected_shifts_from_the_same_source() {
    let (fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let file_of = |items: &[(&str, &str)]| {
        file(
            &items
                .iter()
                .map(|(uid, day)| shift(uid, day))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    let first = file_of(&[("wed", "02"), ("sat", "05"), ("mon", "07")]);
    let reviewed = query(&engine, calendar, "Rota", &first);
    assert_eq!(reviewed.report.add, 3);
    apply(&engine, calendar, &first, &reviewed, &["wed", "sat", "mon"]).unwrap();
    let get = |uid| {
        fx.storage
            .calendar_event_by_uid(calendar, uid)
            .unwrap()
            .unwrap()
    };
    let mut wed = get("wed");
    let sat = get("sat");
    let mon = get("mon");
    wed.reminders = vec![EventReminder { minutes_before: 45 }];
    fx.storage.clone().update_calendar_event(&wed).unwrap();
    let later = file_of(&[("wed", "03"), ("sat", "06"), ("extra", "09")]);
    let elsewhere = query(&engine, calendar, "Other", &later);
    assert_eq!(elsewhere.report.duplicates, 2);
    assert_eq!(elsewhere.entries.len(), 1);
    let preview = query(&engine, calendar, "Rota", &later);
    assert_eq!(preview.entries.len(), 3);
    assert_eq!(preview.report.add, 1);
    assert_eq!(get("wed"), wed);
    assert!(matches!(
        apply(&engine, calendar, &first, &preview, &["wed"]),
        Err(Error::CalendarChanged)
    ));
    assert!(matches!(
        apply(&engine, calendar, &later, &preview, &["wed", "wed"]),
        Err(Error::CalendarChanged)
    ));
    assert!(matches!(
        apply(&engine, calendar, &later, &preview, &["extra", "mon"]),
        Err(Error::CalendarChanged)
    ));
    let mut changed = sat.clone();
    changed.description = Some("Local notes".to_owned());
    fx.storage.clone().update_calendar_event(&changed).unwrap();
    assert!(matches!(
        apply(
            &engine,
            calendar,
            &later,
            &preview,
            &["extra", "wed", "sat"]
        ),
        Err(Error::CalendarChanged)
    ));
    assert_eq!(get("wed"), wed);
    assert!(
        fx.storage
            .calendar_event_by_uid(calendar, "extra")
            .unwrap()
            .is_none()
    );
    let safe = query(&engine, calendar, "Rota", &later);
    assert_eq!(safe.protected, 1);
    fx.clock.set(fx.clock.now() + 180);
    apply(&engine, calendar, &later, &safe, &["wed"]).unwrap();
    let new = get("wed");
    assert_eq!(new.id, wed.id);
    assert_eq!(new.start.seconds, wed.start.seconds + 86_400);
    assert_eq!(new.reminders, wed.reminders);
    assert_eq!(get("sat"), changed);
    assert_eq!(get("mon"), mon);
    assert!(
        fx.storage
            .calendar_event_by_uid(calendar, "extra")
            .unwrap()
            .is_none()
    );
    assert!(fx.storage.outbox(None).unwrap().is_empty());
    assert_eq!(
        engine
            .query(Query::CalendarScheduleNames { calendar })
            .unwrap(),
        Response::CalendarScheduleNames(vec!["Rota".to_owned()])
    );
    if let Response::CalendarExport(bytes) = engine
        .query(Query::CalendarExport {
            calendar,
            event: None,
        })
        .unwrap()
    {
        assert!(!String::from_utf8_lossy(&bytes.0).contains("Rota"));
    } else {
        panic!("expected calendar export");
    }
}

#[test]
fn personal_alarms_stay_with_the_original_instance_or_protect_the_series() {
    let (fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = |day: &str, hour: &str| {
        file(&format!(
            "BEGIN:VEVENT\nUID:weekly\nSUMMARY:Shift\nDTSTART:203001{day}T090000Z\nRRULE:FREQ=WEEKLY;COUNT=5\nEND:VEVENT\nBEGIN:VEVENT\nUID:weekly\nRECURRENCE-ID:20300109T090000Z\nDTSTART:20300109T{hour}0000Z\nEND:VEVENT"
        ))
    };
    let initial = data("02", "10");
    apply(
        &engine,
        calendar,
        &initial,
        &query(&engine, calendar, "Rota", &initial),
        &["weekly"],
    )
    .unwrap();
    let get = || {
        fx.storage
            .calendar_event_by_uid(calendar, "weekly")
            .unwrap()
            .unwrap()
    };
    let mut old = get();
    old.overrides.first_mut().unwrap().reminders = Some(vec![EventReminder { minutes_before: 30 }]);
    let mut custom = unchanged(at(old.start.seconds + 14 * 86_400));
    custom.reminders = Some(vec![]);
    old.overrides.push(custom.clone());
    fx.storage.clone().update_calendar_event(&old).unwrap();
    let other = data("03", "12");
    assert_eq!(query(&engine, calendar, "Rota", &other).protected, 1);
    let moved = data("02", "12");
    let plan = query(&engine, calendar, "Rota", &moved);
    apply(&engine, calendar, &moved, &plan, &["weekly"]).unwrap();
    let saved = get();
    assert_eq!(saved.overrides.len(), 2);
    let changed = saved.overrides.first().unwrap();
    assert_eq!(
        changed.start.as_ref().unwrap().seconds,
        old.start.seconds + 7 * 86_400 + 3 * 3600
    );
    assert_eq!(
        changed.reminders,
        Some(vec![EventReminder { minutes_before: 30 }])
    );
    assert_eq!(saved.overrides.last(), Some(&custom));
    assert!(query(&engine, calendar, "Rota", &moved).entries.is_empty());
}

#[test]
fn a_legacy_uid_is_never_claimed_by_a_named_schedule() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    assert_eq!(
        import(&engine, calendar, &file(&shift("legacy", "01"))).add,
        1
    );
    let newer = file(&shift("legacy", "02"));
    let plan = query(&engine, calendar, "Rota", &newer);
    assert_eq!(plan.report.duplicates, 1);
    assert!(plan.entries.is_empty());
    assert!(
        engine
            .query(Query::CalendarSchedule {
                calendar,
                source: ScheduleSource::Named(" ".to_owned()),
                data: newer
            })
            .is_err()
    );
}
