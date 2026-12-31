//! Exchange local calendars and series without sending meeting updates.

pub(super) mod schedule;

use super::Planner;
use crate::{
    picked_file::PickedFile,
    store::{Message, Store, write_private},
    ui,
};
use fluxmail_proto::{Bytes, Calendar, CalendarEventId, CalendarId, MAX_CALENDAR_BYTES};
use nsh_core::{element::blocking, file_dialog::FileFilter, platform::Os, prelude::*};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn can_save() -> bool {
    matches!(os(), Os::MacOs | Os::Windows | Os::Linux)
}

fn filter() -> FileFilter {
    FileFilter::new(nsh_core::t!("calendar.file.format"), ["ics"])
}

fn read_file(reader: impl Read) -> Result<Bytes, Message> {
    let limit = u64::try_from(MAX_CALENDAR_BYTES).map_err(|e| Message::Internal(e.to_string()))?;
    let mut data = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|e| Message::Unavailable(e.to_string()))?;
    if data.len() > MAX_CALENDAR_BYTES {
        return Err(Message::Label("calendar.file.limit"));
    }
    Ok(Bytes(data))
}

// A second review can open before the last success toast has faded. It
// would cover the footer on a phone. Never dismiss another task's notice.
fn result(planner: Planner, text: String) {
    let notices = planner.store.notifications();
    notices.done(text);
    let id = untracked(|| notices.finished(notices.top_dialog()).map(|(id, _)| id));
    planner.import_notice.set(id);
}

fn next_import(planner: Planner) {
    if let Some(id) = planner.import_notice.get_untracked() {
        planner.store.notifications().dismiss_done(id);
        planner.import_notice.set(None);
    }
}

pub(super) fn import(planner: Planner, calendar: Calendar) {
    next_import(planner);
    let store = planner.store;
    store.run_operation(async move {
        if let Err(error) = load(planner, calendar).await {
            store.report("calendar.file.import_failed", error);
        }
    });
}

async fn pick() -> Result<Option<(String, Bytes, fluxmail_proto::ScheduleSource)>, Message> {
    let selected = file_dialog()
        .title(nsh_core::t!("calendar.file.import"))
        .filter(filter())
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = selected else {
        return Ok(None);
    };
    // Path identity stays local. A mobile picker supplies a temporary
    // copy, so that route needs the explicitly named schedule instead.
    let key = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let data = PickedFile::new(path)
        .read(|path| {
            let file =
                std::fs::File::open(path).map_err(|e| Message::Unavailable(e.to_string()))?;
            read_file(file)
        })
        .await??;
    Ok(Some((
        name,
        data,
        fluxmail_proto::ScheduleSource::FileDigest(key),
    )))
}

async fn load(planner: Planner, calendar: Calendar) -> Result<(), Message> {
    let store = planner.store;
    let Some((name, data, source)) = pick().await? else {
        return Ok(());
    };
    let preview = if can_save() {
        let plan = store
            .calendar_schedule(calendar.id, source.clone(), data.clone())
            .await?;
        if plan.protected > 0 || plan.entries.iter().any(|row| row.previous.is_some()) {
            schedule::open(planner, calendar, source, name, data, plan);
            return Ok(());
        }
        Some(plan)
    } else {
        None
    };
    let report = match &preview {
        Some(plan) => plan.report,
        None => {
            store
                .calendar_import_preview(calendar.id, data.clone())
                .await?
        }
    };
    if report.add == 0 {
        result(
            planner,
            nsh_core::t!(
                "calendar.file.no_changes",
                duplicates = report.duplicates,
                skipped = report.skipped
            ),
        );
        return Ok(());
    }
    let mut detail = nsh_core::t!(
        "calendar.file.detail",
        add = report.add,
        duplicates = report.duplicates,
        skipped = report.skipped
    );
    if report.alarms_skipped > 0 {
        detail.push('\n');
        detail.push_str(&nsh_core::t!(
            "calendar.file.alarms_skipped",
            count = report.alarms_skipped
        ));
    }
    if ui::confirm_text(
        nsh_core::t!("calendar.file.review", name = calendar.name),
        detail,
        "calendar.file.confirm",
    )
    .await?
    {
        if let Some(plan) = preview {
            let selected = plan
                .entries
                .into_iter()
                .map(|change| change.incoming.uid)
                .collect();
            store
                .apply_calendar_schedule(calendar.id, source, data, plan.revision, selected)
                .await?;
        } else {
            store.import_calendar(calendar.id, data, report).await?;
        }
        result(
            planner,
            if report.add == 1 {
                nsh_core::t!("calendar.file.imported_one")
            } else {
                nsh_core::t!("calendar.file.imported", count = report.add)
            },
        );
    }
    Ok(())
}

pub(super) fn export(store: Store, calendar: CalendarId, event: Option<CalendarEventId>) {
    store.run_operation(async move {
        if let Err(error) = save(store, calendar, event).await {
            store.report("calendar.file.export_failed", error);
        }
    });
}

/// Check the exact file that will be written. An exception can list people
/// even if the series has none. Only the first physical line of a property
/// starts with its name, continuation lines have leading whitespace.
fn contains_people(data: &[u8]) -> bool {
    data.split(|byte| *byte == b'\n').any(|line| {
        [b"ATTENDEE".as_slice(), b"ORGANIZER"]
            .into_iter()
            .any(|key| {
                line.strip_prefix(key)
                    .is_some_and(|tail| matches!(tail.first(), Some(b';' | b':')))
            })
    })
}

async fn save(
    store: Store,
    calendar: CalendarId,
    event: Option<CalendarEventId>,
) -> Result<(), Message> {
    let data = store.calendar_export(calendar, event).await?;
    if contains_people(&data.0)
        && !ui::confirm_text(
            nsh_core::t!("calendar.team.roster.export_title"),
            nsh_core::t!("calendar.team.roster.export_detail"),
            "calendar.file.save",
        )
        .await?
    {
        return Ok(());
    }
    let path = file_dialog()
        .title(nsh_core::t!("calendar.file.save"))
        .filter(filter())
        .file_name(if event.is_some() {
            "event.ics"
        } else {
            "calendar.ics"
        })
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    if let Some(path) = path {
        blocking(move || write_private(&path, &data.0))
            .await
            .map_err(|e| Message::Internal(e.to_string()))??;
        store
            .notifications()
            .done(nsh_core::t!("calendar.file.exported"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_export_warns_about_people_even_when_only_an_exception_has_a_list() {
        assert!(contains_people(
            b"SUMMARY:Planning\r\nATTENDEE;CN=B:\r\n mailto:b@work.test\r\n"
        ));
        assert!(contains_people(b"ORGANIZER:mailto:planner@work.test\r\n"));
        assert!(!contains_people(
            b"DESCRIPTION:ATTENDEE:tag\r\n ATTENDEE:tag\r\n"
        ));
    }
}
