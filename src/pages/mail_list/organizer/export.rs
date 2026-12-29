//! Receipt register for a spreadsheet. The only data written are the
//! selected rows. User-supplied cells and mail headers are untrusted text.

use fluxmail_proto::OrganizerItem;
use nsh_core::{element::blocking, prelude::*};

use super::{model, receipts};
use crate::{
    pages::records,
    store::{Message, Store, write_private},
    ui,
};

fn cell(value: String) -> String {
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

fn table(store: Store, rows: &[OrganizerItem]) -> Result<Vec<u8>, Message> {
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    let failed = |error: csv::Error| Message::Internal(error.to_string());
    writer
        .write_record(
            [
                "organizer.csv.date",
                "mail.smart.account",
                "mail.smart.from",
                "mail.smart.subject",
                "mail.advanced.filename",
                "organizer.expense.number",
                "organizer.expense.currency",
                "organizer.expense.amount",
                "organizer.status",
                "organizer.note",
            ]
            .map(|key| nsh_core::t!(key)),
        )
        .map_err(failed)?;
    for row in rows {
        let m = &row.message;
        let data = row.record.expense.as_ref();
        let status = data.map_or("organizer.review", |e| records::expense_label(e.status));
        writer
            .write_record(
                [
                    records::date_text(m.date),
                    store.folder_account_address(m.account),
                    model::sender(row),
                    m.subject.clone(),
                    row.file.clone().unwrap_or_default(),
                    data.map(|e| e.number.clone()).unwrap_or_default(),
                    data.map(|e| e.currency.clone()).unwrap_or_default(),
                    data.and_then(|e| e.hundredths)
                        .map(records::amount_text)
                        .unwrap_or_default(),
                    nsh_core::t!(status),
                    data.map(|e| e.note.clone()).unwrap_or_default(),
                ]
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

pub(super) fn success(count: usize) -> String {
    if is_desktop() {
        nsh_core::t!("organizer.export.done", count = count)
    } else {
        nsh_core::t!("organizer.copy_done", count = count)
    }
}

pub(super) async fn expenses(store: Store, rows: &[OrganizerItem]) -> Result<bool, Message> {
    let review = receipts::Review::of(rows);
    if !is_desktop() {
        let title = nsh_core::t!("organizer.copy_title", count = rows.len());
        let detail = format!(
            "{}\n\n{}",
            review.text(),
            nsh_core::t!("organizer.copy_hint")
        );
        if !ui::confirm_text(title, detail, "organizer.copy_confirm").await? {
            return Ok(false);
        }
        let data = String::from_utf8(table(store, rows)?)
            .map_err(|error| Message::Internal(error.to_string()))?;
        if set_clipboard_text(data.trim_start_matches('\u{feff}').to_owned()).await
            == ClipboardWrite::Failed
        {
            return Err(Message::Label("organizer.copy_failed"));
        }
        return Ok(true);
    }
    if review.repeated()
        && !ui::confirm_text(
            nsh_core::t!("organizer.duplicate.title"),
            review.text(),
            "organizer.export_anyway",
        )
        .await?
    {
        return Ok(false);
    }
    let data = table(store, rows)?;
    let path = file_dialog()
        .title(nsh_core::t!("organizer.export"))
        .file_name("expenses.csv")
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = path else {
        return Ok(false);
    };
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
