//! Follow-ups and receipts for a spreadsheet. The only data written are the
//! selected rows. User-supplied cells and mail headers are untrusted text.

use fluxmail_proto::OrganizerItem;
use nsh_core::{element::blocking, prelude::*};

use super::{Center, Kind, model, receipts, steps};
use crate::{
    pages::records,
    store::{Message, Store, write_private},
    ui,
};

pub(super) fn cell(value: String) -> String {
    let first = value
        .trim_start_matches(|ch: char| {
            ch.is_whitespace() || ch.is_control() || matches!(ch, '\u{feff}' | '\u{200b}')
        })
        .chars()
        .next();
    if matches!(
        first,
        Some('=' | '+' | '-' | '@' | '＝' | '＋' | '－' | '＠')
    ) || value.starts_with(['\r', '\n', '\t'])
    {
        format!("'{value}")
    } else {
        value
    }
}

// Keep the offset for reminders crossing a time-zone or daylight-saving
// boundary when the spreadsheet is opened on a different device.
pub(super) fn date_time(at: Option<i64>) -> String {
    at.and_then(|v| jiff::Timestamp::from_second(v).ok())
        .map(|stamp| {
            stamp
                .to_zoned_datetime(ui::local_zone())
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string()
        })
        .unwrap_or_default()
}

fn table(store: Store, kind: Kind, rows: &[OrganizerItem]) -> Result<Vec<u8>, Message> {
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    let failed = |error: csv::Error| Message::Internal(error.to_string());
    let fields = match kind {
        Kind::Expense => [
            "mail.advanced.filename",
            "organizer.expense.number",
            "organizer.expense.currency",
            "organizer.expense.amount",
            "organizer.status",
            "organizer.note",
        ],
        Kind::Task => [
            "organizer.status",
            "organizer.csv.due",
            "organizer.task.alarm",
            "organizer.csv.snoozed",
            "organizer.aside",
            "organizer.note",
        ],
    };
    let common = [
        "organizer.csv.date",
        "mail.smart.account",
        "mail.smart.from",
        "mail.smart.subject",
    ];
    let labels = (kind == Kind::Task)
        .then_some(["organizer.team.project", "organizer.team.person"])
        .into_iter()
        .flatten();
    let actions = kind == Kind::Task && steps::present(rows);
    writer
        .write_record(
            common
                .into_iter()
                .chain(fields)
                .chain(labels)
                .chain(actions.then_some(steps::COLUMNS).into_iter().flatten())
                .map(|key| nsh_core::t!(key)),
        )
        .map_err(failed)?;
    for row in rows {
        let m = &row.message;
        let common = [
            records::date_text(m.date),
            store.folder_account_address(m.account),
            model::sender(row),
            m.subject.clone(),
        ];
        // A single message can have both records. Don't disclose the other
        // record's note or financial details when exporting a selection.
        let fields = match kind {
            Kind::Expense => {
                let data = row.record.expense.as_ref();
                let status = data.map_or("organizer.review", |e| records::expense_label(e.status));
                [
                    data.filter(|invoice| !invoice.originals.is_empty())
                        .map(|invoice| {
                            invoice
                                .originals
                                .iter()
                                .map(|file| file.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        })
                        .or_else(|| row.file.clone())
                        .unwrap_or_default(),
                    data.map(|e| e.number.clone()).unwrap_or_default(),
                    data.map(|e| e.currency.clone()).unwrap_or_default(),
                    data.and_then(|e| e.hundredths)
                        .map(records::amount_text)
                        .unwrap_or_default(),
                    nsh_core::t!(status),
                    data.map(|e| e.note.clone()).unwrap_or_default(),
                ]
            }
            Kind::Task => {
                let task = row.record.task.as_ref();
                let (status, due) = model::task(row);
                [
                    nsh_core::t!(records::task_label(status)),
                    date_time(due),
                    date_time(task.and_then(|t| t.remind_at)),
                    date_time(m.snoozed_until),
                    if m.set_aside {
                        nsh_core::t!("organizer.aside")
                    } else {
                        String::new()
                    },
                    task.map(|t| t.note.clone()).unwrap_or_default(),
                ]
            }
        };
        let labels = (kind == Kind::Task)
            .then(|| {
                let task = row.record.task.as_ref();
                [
                    task.map(|t| t.project.clone()).unwrap_or_default(),
                    task.map(|t| t.person.clone()).unwrap_or_default(),
                ]
            })
            .into_iter()
            .flatten();
        let details = actions
            .then(|| steps::fields(row.record.task.as_ref()))
            .into_iter()
            .flatten();
        writer
            .write_record(
                common
                    .into_iter()
                    .chain(fields)
                    .chain(labels)
                    .chain(details)
                    .map(cell),
            )
            .map_err(failed)?;
    }
    writer
        .into_inner()
        .map_err(|error| Message::Internal(error.to_string()))
}

pub(super) fn label() -> &'static str {
    if is_desktop() {
        "organizer.export"
    } else {
        "organizer.copy_csv"
    }
}

pub(super) fn success(kind: Kind, count: usize) -> String {
    let key = match (kind, is_desktop()) {
        (Kind::Task, true) => "organizer.task.exported",
        (Kind::Task, false) => "organizer.task.copied",
        (Kind::Expense, true) if count == 1 => return nsh_core::t!("organizer.export.done_one"),
        (Kind::Expense, true) => "organizer.export.done",
        (Kind::Expense, false) => "organizer.copy_done",
    };
    nsh_core::t!(key, count = count)
}

pub(super) async fn selected(
    state: Center,
    kind: Kind,
    rows: &[OrganizerItem],
) -> Result<bool, Message> {
    let store = state.store;
    // Export each matching invoice separately. Validate the original,
    // unsplit mail rows again after the picker or copy confirmation.
    let checked = rows;
    let expanded = (kind == Kind::Expense)
        .then(|| super::invoices::rows(rows, &untracked(|| state.query().view)));
    let rows = expanded.as_deref().unwrap_or(rows);
    let review = (kind == Kind::Expense).then(|| receipts::Review::of(rows));
    let actions = kind == Kind::Task && steps::present(rows);
    // A filter for one person's actions narrows the set of messages, not
    // the fields in the full personal export. Explain the difference
    // before the clipboard or a save picker can receive these records.
    let filtered = actions && untracked(|| model::action_owner(&state.query().view).is_some());
    if !is_desktop() {
        let (title, detail, failed) = if let Some(review) = review {
            (
                if rows.len() == 1 {
                    nsh_core::t!("organizer.copy_title_one")
                } else {
                    nsh_core::t!("organizer.copy_title", count = rows.len())
                },
                format!(
                    "{}\n\n{}",
                    review.text(),
                    nsh_core::t!("organizer.copy_hint")
                ),
                "organizer.copy_failed",
            )
        } else {
            (
                if rows.len() == 1 {
                    nsh_core::t!("organizer.task.copy_title_one")
                } else {
                    nsh_core::t!("organizer.task.copy_title", count = rows.len())
                },
                format!(
                    "{} {}",
                    nsh_core::t!("organizer.task.copy_hint"),
                    nsh_core::t!(if filtered {
                        "office.nudge.export_actions"
                    } else if actions {
                        "organizer.steps.csv_hint"
                    } else {
                        "organizer.team.csv_hint"
                    })
                ),
                "organizer.task.copy_failed",
            )
        };
        if !ui::confirm_text(title, detail, "organizer.copy_confirm").await?
            || !state.current(kind, checked).await?
        {
            return Ok(false);
        }
        let data = String::from_utf8(table(store, kind, rows)?)
            .map_err(|error| Message::Internal(error.to_string()))?;
        if set_clipboard_text(data.trim_start_matches('\u{feff}').to_owned()).await
            == ClipboardWrite::Failed
        {
            return Err(Message::Label(failed));
        }
        return Ok(true);
    }
    if filtered
        && !ui::confirm_text(
            nsh_core::t!("office.nudge.export_title"),
            nsh_core::t!("office.nudge.export_scope"),
            "office.nudge.export_all",
        )
        .await?
    {
        return Ok(false);
    }
    if let Some(review) = review
        && let Some(title) = review.warning()
        && !ui::confirm_text(
            nsh_core::t!(title),
            review.text(),
            "organizer.export_anyway",
        )
        .await?
    {
        return Ok(false);
    }
    if state.stopped() {
        return Ok(false);
    }
    let path = file_dialog()
        .title(nsh_core::t!(if actions {
            "organizer.steps.csv_export"
        } else {
            "organizer.export"
        }))
        .file_name(match kind {
            Kind::Expense => "expenses.csv",
            Kind::Task => "follow-ups.csv",
        })
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = path else {
        return Ok(false);
    };
    if !state.current(kind, checked).await? {
        return Ok(false);
    }
    let data = table(store, kind, rows)?;
    blocking(move || write_private(&path, &data))
        .await
        .map_err(|error| Message::Internal(error.to_string()))??;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreadsheet_cells_never_evaluate_a_sender_supplied_formula() {
        for input in [
            "+42",
            " =1+1",
            "\t@SUM(B9)",
            "\u{feff}-5",
            "＝1+2",
            "\nplain",
        ] {
            assert!(cell(input.to_owned()).starts_with('\''));
        }
        for input in ["42.05", "Travel, taxi", "invoice #2", "dev@example.org"] {
            assert_eq!(cell(input.to_owned()), input);
        }
    }
}
