//! Calendars and their events in SQLite.

use fluxmail_engine::{CalendarReminderFire, StorageError};
use fluxmail_proto::{
    AccountId, Calendar, CalendarEvent, CalendarEventId, CalendarId, CalendarKind, EventStatus,
    EventTime, KeywordHue, MessageId,
};
use sea_orm::sea_query::Value;
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::{decode, encode, tag_color_from_text, tag_color_text};
use crate::db::{column, exec, query, write};

use fluxmail_proto::CalendarHold;

fn hold_row(row: &sea_orm::QueryResult) -> Result<CalendarHold, StorageError> {
    let mut held: CalendarHold = decode(&column::<String>(row, "data")?)?;
    held.id = column(row, "id")?;
    Ok(held)
}

pub(crate) fn calendar_holds(
    db: &impl ConnectionTrait,
    now: i64,
) -> Result<Vec<CalendarHold>, StorageError> {
    query(
        db,
        "SELECT id, data FROM calendar_holds WHERE expires > ? ORDER BY id",
        vec![now.into()],
    )?
    .iter()
    .map(hold_row)
    .collect()
}

pub(crate) fn change_calendar_hold(
    db: &DatabaseConnection,
    now: i64,
    expected: Option<&CalendarHold>,
    next: Option<&CalendarHold>,
) -> Result<bool, StorageError> {
    if let Some(next) = next
        && (next.expires <= now || next.id != expected.map_or(0, |hold| hold.id))
    {
        return Ok(false);
    }
    write(db, |tx| {
        match (expected, next) {
            (None, Some(next)) => {
                exec(
                    tx,
                    "INSERT INTO calendar_holds (account_id, identity_id, expires, data)
                    VALUES (?, ?, ?, ?)",
                    vec![
                        next.account.get().into(),
                        next.identity.get().into(),
                        next.expires.into(),
                        encode(next)?.into(),
                    ],
                )?;
            }
            (Some(expected), replacement) => {
                let found = query(
                    tx,
                    "SELECT id, data FROM calendar_holds WHERE id = ? AND expires > ?",
                    vec![expected.id.into(), now.into()],
                )?;
                if found.first().map(hold_row).transpose()?.as_ref() != Some(expected) {
                    return Ok(false);
                }
                if let Some(next) = replacement {
                    exec(tx, "UPDATE calendar_holds SET account_id = ?, identity_id = ?, expires = ?, data = ?
                        WHERE id = ?", vec![next.account.get().into(), next.identity.get().into(), next.expires.into(), encode(next)?.into(), next.id.into()])?;
                } else {
                    exec(
                        tx,
                        "DELETE FROM calendar_holds WHERE id = ?",
                        vec![expected.id.into()],
                    )?;
                }
            }
            _ => return Ok(false),
        }
        exec(
            tx,
            "DELETE FROM calendar_holds WHERE expires <= ?",
            vec![now.into()],
        )?;
        Ok(true)
    })
}

fn kind_text(kind: CalendarKind) -> &'static str {
    match kind {
        CalendarKind::Local => "local",
        CalendarKind::Invitations => "invitations",
    }
}

fn kind_from_text(text: &str) -> Result<CalendarKind, StorageError> {
    match text {
        "local" => Ok(CalendarKind::Local),
        "invitations" => Ok(CalendarKind::Invitations),
        other => Err(StorageError::backend(crate::convert::Unrecognized {
            what: "calendar kind",
            value: other.to_owned(),
        })),
    }
}

fn status_text(status: EventStatus) -> &'static str {
    match status {
        EventStatus::Tentative => "tentative",
        EventStatus::Confirmed => "confirmed",
        EventStatus::Cancelled => "cancelled",
    }
}

fn status_from_text(text: &str) -> Result<EventStatus, StorageError> {
    match text {
        "tentative" => Ok(EventStatus::Tentative),
        "confirmed" => Ok(EventStatus::Confirmed),
        "cancelled" => Ok(EventStatus::Cancelled),
        other => Err(StorageError::backend(crate::convert::Unrecognized {
            what: "event status",
            value: other.to_owned(),
        })),
    }
}

fn calendar_row(row: &sea_orm::QueryResult) -> Result<Calendar, StorageError> {
    let color: String = column(row, "color")?;
    let kind: String = column(row, "kind")?;
    let account: Option<i64> = column(row, "account_id")?;
    Ok(Calendar {
        id: CalendarId::new(column(row, "id")?),
        name: column(row, "name")?,
        color: tag_color_from_text(&color)?,
        kind: kind_from_text(&kind)?,
        account: account.map(AccountId::new),
        enabled: column::<i64>(row, "enabled")? != 0,
        read_only: column::<i64>(row, "read_only")? != 0,
    })
}

fn event_row(row: &sea_orm::QueryResult) -> Result<CalendarEvent, StorageError> {
    let start: String = column(row, "start_json")?;
    let end: String = column(row, "end_json")?;
    let exdates: String = column(row, "exdates")?;
    let overrides: String = column(row, "overrides")?;
    let status: String = column(row, "status")?;
    let organizer: String = column(row, "organizer")?;
    let attendees: String = column(row, "attendees")?;
    let reminders: String = column(row, "reminders")?;
    let message: Option<i64> = column(row, "message_id")?;
    Ok(CalendarEvent {
        schedule: column::<Option<String>>(row, "schedule")?
            .as_deref()
            .map(decode)
            .transpose()?,
        transparent: column::<i64>(row, "transparent")? != 0,
        id: CalendarEventId::new(column(row, "id")?),
        calendar: CalendarId::new(column(row, "calendar_id")?),
        uid: column(row, "uid")?,
        summary: column(row, "summary")?,
        description: column(row, "description")?,
        location: column(row, "location")?,
        start: decode::<EventTime>(&start)?,
        end: decode::<EventTime>(&end)?,
        recurrence: column(row, "recurrence")?,
        exdates: decode(&exdates)?,
        overrides: decode(&overrides)?,
        status: status_from_text(&status)?,
        organizer: decode(&organizer)?,
        attendees: decode(&attendees)?,
        reminders: decode(&reminders)?,
        message: message.map(MessageId::new),
        created: column(row, "created")?,
        updated: column(row, "updated")?,
    })
}

const EVENT_COLUMNS: &str = "id, calendar_id, uid, summary, description, location, start_json, \
     end_json, recurrence, exdates, overrides, status, organizer, attendees, reminders, \
     message_id, created, updated, transparent, schedule";

pub(crate) fn calendars(db: &impl ConnectionTrait) -> Result<Vec<Calendar>, StorageError> {
    query(
        db,
        "SELECT id, name, color, kind, account_id, enabled, read_only FROM calendars WHERE parking = 0 ORDER BY id",
        Vec::new(),
    )?
    .iter()
    .map(calendar_row)
    .collect()
}

pub(crate) fn insert_calendar(
    db: &DatabaseConnection,
    name: &str,
    color: KeywordHue,
    kind: CalendarKind,
    account: Option<AccountId>,
    enabled: bool,
) -> Result<Calendar, StorageError> {
    let color = tag_color_text(color)?;
    let read_only = kind == CalendarKind::Invitations;
    write(db, |txn| {
        exec(
            txn,
            "INSERT INTO calendars (name, color, kind, account_id, enabled, read_only) \
             VALUES (?, ?, ?, ?, ?, ?)",
            vec![
                name.to_owned().into(),
                color.clone().into(),
                kind_text(kind).into(),
                Value::BigInt(account.map(AccountId::get)),
                i64::from(enabled).into(),
                i64::from(read_only).into(),
            ],
        )?;
        let rows = query(txn, "SELECT last_insert_rowid() AS id", Vec::new())?;
        let row = rows
            .first()
            .ok_or_else(|| StorageError::backend(std::io::Error::other("no calendar id")))?;
        Ok(Calendar {
            id: CalendarId::new(column(row, "id")?),
            name: name.to_owned(),
            color: tag_color_from_text(&color)?,
            kind,
            account,
            enabled,
            read_only,
        })
    })
}

pub(crate) fn update_calendar(
    db: &DatabaseConnection,
    calendar: &Calendar,
) -> Result<bool, StorageError> {
    let color = tag_color_text(calendar.color)?;
    write(db, |txn| {
        let changed = exec(
            txn,
            "UPDATE calendars SET name = ?, color = ?, enabled = ? WHERE id = ? AND parking = 0",
            vec![
                calendar.name.clone().into(),
                color.clone().into(),
                i64::from(calendar.enabled).into(),
                calendar.id.get().into(),
            ],
        )?;
        Ok(changed > 0)
    })
}

pub(crate) fn delete_calendar(
    db: &DatabaseConnection,
    id: CalendarId,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let removed = exec(
            txn,
            "DELETE FROM calendars WHERE id = ? AND parking = 0",
            vec![id.get().into()],
        )?;
        if removed > 0 {
            exec(
                txn,
                "DELETE FROM calendar_reminder_fires WHERE event_id IN \
                 (SELECT id FROM calendar_events WHERE calendar_id = ?)",
                vec![id.get().into()],
            )?;
            exec(
                txn,
                "DELETE FROM calendar_events WHERE calendar_id = ?",
                vec![id.get().into()],
            )?;
        }
        Ok(removed > 0)
    })
}

// Even an exact id from a still-open tab must not resolve while its
// delegated mailbox is closed. Keep local and disabled calendars queryable.
const ACTIVE_EVENT: &str = "calendar_id IN (SELECT id FROM calendars WHERE parking = 0)";
const ACTIVE_FIRE: &str = "EXISTS (SELECT 1 FROM calendar_events e JOIN calendars c
    ON e.calendar_id = c.id WHERE e.id = calendar_reminder_fires.event_id AND c.parking = 0)";

pub(crate) fn calendar_event(
    db: &impl ConnectionTrait,
    id: CalendarEventId,
) -> Result<Option<CalendarEvent>, StorageError> {
    let sql =
        format!("SELECT {EVENT_COLUMNS} FROM calendar_events WHERE id = ? AND {ACTIVE_EVENT}");
    query(db, &sql, vec![id.get().into()])?
        .first()
        .map(event_row)
        .transpose()
}

pub(crate) fn calendar_event_by_uid(
    db: &impl ConnectionTrait,
    calendar: CalendarId,
    uid: &str,
) -> Result<Option<CalendarEvent>, StorageError> {
    let sql = format!(
        "SELECT {EVENT_COLUMNS} FROM calendar_events WHERE calendar_id = ? AND uid = ? AND {ACTIVE_EVENT} LIMIT 1"
    );
    query(db, &sql, vec![calendar.get().into(), uid.to_owned().into()])?
        .first()
        .map(event_row)
        .transpose()
}

pub(crate) fn calendar_events(
    db: &impl ConnectionTrait,
    from: i64,
    to: i64,
) -> Result<Vec<CalendarEvent>, StorageError> {
    // Floating times are wall clocks, not instants: widen the coarse filter
    // by a day so expansion can compare them in the queried zone.
    let sql = format!(
        "SELECT {EVENT_COLUMNS} FROM calendar_events \
         WHERE {ACTIVE_EVENT} AND (recurrence IS NOT NULL OR (start_seconds < ? AND end_seconds > ?)) \
         ORDER BY start_seconds, id"
    );
    query(
        db,
        &sql,
        vec![
            to.saturating_add(86_400).into(),
            from.saturating_sub(86_400).into(),
        ],
    )?
    .iter()
    .map(event_row)
    .collect()
}

fn event_values(event: &CalendarEvent) -> Result<Vec<Value>, StorageError> {
    Ok(vec![
        event.calendar.get().into(),
        event.uid.clone().into(),
        event.summary.clone().into(),
        event.description.clone().into(),
        event.location.clone().into(),
        encode(&event.start)?.into(),
        encode(&event.end)?.into(),
        event.start.seconds.into(),
        event.end.seconds.into(),
        event.recurrence.clone().into(),
        encode(&event.exdates)?.into(),
        encode(&event.overrides)?.into(),
        status_text(event.status).into(),
        encode(&event.organizer)?.into(),
        encode(&event.attendees)?.into(),
        encode(&event.reminders)?.into(),
        Value::BigInt(event.message.map(MessageId::get)),
        event.created.into(),
        event.updated.into(),
        i64::from(event.transparent).into(),
        event.schedule.as_ref().map(encode).transpose()?.into(),
    ])
}

const INSERT_EVENT: &str = "INSERT INTO calendar_events (calendar_id, uid, summary, description, location, \
             start_json, end_json, start_seconds, end_seconds, recurrence, exdates, overrides, \
             status, organizer, attendees, reminders, message_id, created, updated, transparent, schedule) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";

fn active_calendar(db: &impl ConnectionTrait, id: CalendarId) -> Result<bool, StorageError> {
    Ok(!query(
        db,
        "SELECT 1 FROM calendars WHERE id = ? AND parking = 0",
        vec![id.get().into()],
    )?
    .is_empty())
}

fn require_calendar(db: &impl ConnectionTrait, id: CalendarId) -> Result<(), StorageError> {
    if active_calendar(db, id)? {
        Ok(())
    } else {
        Err(StorageError::backend(std::io::Error::other(
            "calendar is no longer available",
        )))
    }
}

pub(crate) fn import_events(
    db: &DatabaseConnection,
    events: &[CalendarEvent],
) -> Result<(), StorageError> {
    write(db, |txn| {
        let mut checked = std::collections::HashSet::new();
        for event in events {
            if checked.insert(event.calendar) {
                require_calendar(txn, event.calendar)?;
            }
            exec(txn, INSERT_EVENT, event_values(event)?)?;
        }
        Ok(())
    })
}

pub(crate) fn insert_calendar_event(
    db: &DatabaseConnection,
    event: &CalendarEvent,
    fires: &[CalendarReminderFire],
) -> Result<CalendarEvent, StorageError> {
    let values = event_values(event)?;
    write(db, |txn| {
        require_calendar(txn, event.calendar)?;
        debug_assert_eq!(INSERT_EVENT.matches('?').count(), values.len());
        exec(txn, INSERT_EVENT, values.clone())?;
        let rows = query(txn, "SELECT last_insert_rowid() AS id", Vec::new())?;
        let row = rows
            .first()
            .ok_or_else(|| StorageError::backend(std::io::Error::other("no event id")))?;
        let mut stored = event.clone();
        stored.id = CalendarEventId::new(column(row, "id")?);
        for fire in fires {
            insert_fire(txn, stored.id, fire)?;
        }
        Ok(stored)
    })
}

pub(crate) fn update_calendar_event(
    db: &DatabaseConnection,
    event: &CalendarEvent,
) -> Result<bool, StorageError> {
    write(db, |txn| update_event(txn, event))
}

fn update_event(txn: &impl ConnectionTrait, event: &CalendarEvent) -> Result<bool, StorageError> {
    let mut values = event_values(event)?;
    values.push(event.id.get().into());
    if !active_calendar(txn, event.calendar)? {
        return Ok(false);
    }
    let changed = exec(
        txn,
        &format!(
            "UPDATE calendar_events SET calendar_id = ?, uid = ?, summary = ?, description = ?, \
             location = ?, start_json = ?, end_json = ?, start_seconds = ?, end_seconds = ?, \
             recurrence = ?, exdates = ?, overrides = ?, status = ?, organizer = ?, \
             attendees = ?, reminders = ?, message_id = ?, created = ?, updated = ?, transparent = ?, schedule = ? WHERE id = ? AND {ACTIVE_EVENT}"
        ),
        values,
    )?;
    Ok(changed > 0)
}

pub(crate) fn apply_schedule(
    db: &DatabaseConnection,
    changes: &[fluxmail_proto::ScheduleChange],
) -> Result<bool, StorageError> {
    if changes.is_empty() {
        return Ok(false);
    }
    write(db, |tx| {
        let mut seen = std::collections::HashSet::new();
        for change in changes {
            let next = &change.incoming;
            require_calendar(tx, next.calendar)?;
            if !seen.insert((next.calendar, next.uid.as_str()))
                || calendar_event_by_uid(tx, next.calendar, &next.uid)?.as_ref()
                    != change.previous.as_deref()
                || change
                    .previous
                    .as_ref()
                    .is_some_and(|old| old.id != next.id)
            {
                return Ok(false);
            }
        }
        for change in changes {
            let next = &change.incoming;
            if change.previous.is_some() {
                if !update_event(tx, next)? {
                    return Err(StorageError::backend(std::io::Error::other(
                        "calendar event disappeared",
                    )));
                }
            } else {
                exec(tx, INSERT_EVENT, event_values(next)?)?;
            }
        }
        Ok(true)
    })
}

pub(crate) fn delete_calendar_event(
    db: &DatabaseConnection,
    id: CalendarEventId,
) -> Result<Option<Vec<CalendarReminderFire>>, StorageError> {
    write(db, |txn| {
        let changed = exec(
            txn,
            &format!("DELETE FROM calendar_events WHERE id = ? AND {ACTIVE_EVENT}"),
            vec![id.get().into()],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let rows = query(
            txn,
            &format!(
                "DELETE FROM calendar_reminder_fires WHERE event_id = ? RETURNING {FIRE_COLUMNS}"
            ),
            vec![id.get().into()],
        )?;
        rows.iter()
            .map(fire_row)
            .collect::<Result<_, _>>()
            .map(Some)
    })
}

const FIRE_COLUMNS: &str =
    "occurrence, minutes_before, fired_at, instance_start, notice_token, snoozed_until";

fn fire_row(row: &sea_orm::QueryResult) -> Result<CalendarReminderFire, StorageError> {
    Ok(CalendarReminderFire {
        occurrence: column(row, "occurrence")?,
        minutes_before: u32::try_from(column::<i64>(row, "minutes_before")?)
            .map_err(StorageError::backend)?,
        fired_at: column(row, "fired_at")?,
        instance_start: column(row, "instance_start")?,
        notice_token: column(row, "notice_token")?,
        snoozed_until: column(row, "snoozed_until")?,
    })
}

fn fired_event(
    row: &sea_orm::QueryResult,
) -> Result<(CalendarEventId, CalendarReminderFire), StorageError> {
    Ok((
        CalendarEventId::new(column(row, "event_id")?),
        fire_row(row)?,
    ))
}

pub(crate) fn calendar_reminder_by_token(
    db: &impl ConnectionTrait,
    token: &str,
) -> Result<Option<(CalendarEventId, CalendarReminderFire)>, StorageError> {
    query(
        db,
        &format!(
            "SELECT event_id, {FIRE_COLUMNS} FROM calendar_reminder_fires WHERE notice_token = ? AND {ACTIVE_FIRE}"
        ),
        vec![token.to_owned().into()],
    )?
    .first()
    .map(fired_event)
    .transpose()
}

pub(crate) fn snoozed_calendar_reminders(
    db: &impl ConnectionTrait,
) -> Result<Vec<(CalendarEventId, CalendarReminderFire)>, StorageError> {
    query(
        db,
        &format!("SELECT event_id, {FIRE_COLUMNS} FROM calendar_reminder_fires WHERE snoozed_until IS NOT NULL AND {ACTIVE_FIRE}"),
        Vec::new(),
    )?.iter().map(fired_event).collect()
}

pub(crate) fn calendar_reminder_fired(
    db: &impl ConnectionTrait,
    event: CalendarEventId,
    occurrence: i64,
    minutes_before: u32,
) -> Result<bool, StorageError> {
    let rows = query(
        db,
        &format!(
            "SELECT 1 AS held FROM calendar_reminder_fires \
         WHERE event_id = ? AND occurrence = ? AND minutes_before = ? AND {ACTIVE_FIRE}"
        ),
        vec![event.get().into(), occurrence.into(), minutes_before.into()],
    )?;
    Ok(!rows.is_empty())
}

fn insert_fire(
    db: &impl ConnectionTrait,
    event: CalendarEventId,
    fire: &CalendarReminderFire,
) -> Result<bool, StorageError> {
    let changed = exec(
        db,
        &format!(
            "INSERT INTO calendar_reminder_fires (event_id, {FIRE_COLUMNS}) \
         VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(event_id, occurrence, minutes_before) DO NOTHING"
        ),
        vec![
            event.get().into(),
            fire.occurrence.into(),
            fire.minutes_before.into(),
            fire.fired_at.into(),
            Value::BigInt(fire.instance_start),
            fire.notice_token.clone().into(),
            Value::BigInt(fire.snoozed_until),
        ],
    )?;
    Ok(changed > 0)
}

pub(crate) fn save_calendar_reminder(
    db: &DatabaseConnection,
    event: CalendarEventId,
    fire: &CalendarReminderFire,
    previous: Option<&str>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        if query(
            txn,
            &format!("SELECT 1 FROM calendar_events WHERE id = ? AND {ACTIVE_EVENT}"),
            vec![event.get().into()],
        )?
        .is_empty()
        {
            return Ok(false);
        }
        if let Some(token) = previous {
            let changed = exec(
                txn,
                "UPDATE calendar_reminder_fires SET fired_at = ?, instance_start = ?, \
                 notice_token = ?, snoozed_until = ? WHERE event_id = ? AND occurrence = ? \
                 AND minutes_before = ? AND notice_token = ?",
                vec![
                    fire.fired_at.into(),
                    Value::BigInt(fire.instance_start),
                    fire.notice_token.clone().into(),
                    Value::BigInt(fire.snoozed_until),
                    event.get().into(),
                    fire.occurrence.into(),
                    fire.minutes_before.into(),
                    token.to_owned().into(),
                ],
            )?;
            return Ok(changed > 0);
        }
        let inserted = insert_fire(txn, event, fire)?;
        // Keep a season of fires; older events cannot remind again.
        exec(
            txn,
            &format!(
                "DELETE FROM calendar_reminder_fires WHERE snoozed_until IS NULL AND fired_at < ? AND {ACTIVE_FIRE}"
            ),
            vec![fire.fired_at.saturating_sub(90 * 86_400).into()],
        )?;
        Ok(inserted)
    })
}
