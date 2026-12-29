//! Only the fields in the reviewed reimbursement statement are shared.
//! The full personal export contains extra data and must stay separate.

use fluxmail_proto::{
    AccountId, AttachmentContent, Bytes, ExpenseStatus, NewAttachment, OrganizerItem,
};

use super::super::{export::cell, receipts::Review};
use super::{line, records, team};
use crate::store::Message;

pub(super) fn validate(rows: &[OrganizerItem]) -> Result<AccountId, Message> {
    let account = team::account(rows).map_err(|_| Message::Label("office.claim.mixed"))?;
    for row in rows {
        let Some(receipt) = &row.record.expense else {
            return Err(Message::Label("office.claim.pending"));
        };
        if receipt.status != ExpenseStatus::Pending {
            return Err(Message::Label("office.claim.pending"));
        }
        if receipt.hundredths.is_none() || receipt.currency.trim().is_empty() {
            return Err(Message::Label("office.claim.missing"));
        }
    }
    Ok(account)
}

pub(super) fn warning(rows: &[OrganizerItem]) -> Option<String> {
    let review = Review::of(rows);
    review.warning().map(|_| review.numbers())
}

/// Only the reviewed fields are carried to the current editor. The original
/// message, its sender, other records and omitted notes stay behind.
pub(super) fn sources(
    rows: &[OrganizerItem],
    notes_included: bool,
) -> std::rc::Rc<[crate::nav::ReceiptSource]> {
    rows.iter()
        .filter_map(|row| {
            let mut receipt = row.record.expense.clone()?;
            if !notes_included {
                receipt.note.clear();
            }
            Some(crate::nav::ReceiptSource {
                message: row.message.id,
                date: row.message.date,
                receipt,
                notes_included,
            })
        })
        .collect()
}

struct Row {
    date: String,
    number: String,
    currency: String,
    amount: String,
    note: Option<String>,
}

fn lines(rows: &[OrganizerItem], notes: bool) -> impl Iterator<Item = Row> {
    rows.iter().filter_map(move |row| {
        let receipt = row.record.expense.as_ref()?;
        Some(Row {
            date: records::date_text(row.message.date),
            number: line(&receipt.number),
            currency: receipt.currency.clone(),
            amount: records::amount_text(receipt.hundredths?),
            note: notes.then(|| line(&receipt.note)),
        })
    })
}

pub(super) fn statement(rows: &[OrganizerItem], notes: bool) -> String {
    let mut body = vec![nsh_core::t!(
        "office.claim.total",
        count = rows.len(),
        total = Review::of(rows).amounts()
    )];
    for (index, row) in lines(rows, notes).enumerate() {
        let number = if row.number.is_empty() {
            nsh_core::t!("office.claim.no_number")
        } else {
            row.number
        };
        let mut text = nsh_core::t!(
            "office.claim.row",
            index = index + 1,
            date = row.date,
            number = number,
            currency = row.currency,
            amount = row.amount
        );
        if let Some(note) = row.note.filter(|s| !s.is_empty()) {
            text.push('\n');
            text.push_str(&nsh_core::t!("organizer.team.handoff_note", note = note));
        }
        body.push(text);
    }
    body.join("\n\n")
}

pub(super) fn spreadsheet(rows: &[OrganizerItem], notes: bool) -> Result<NewAttachment, Message> {
    validate(rows)?;
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    let failed = |error: csv::Error| Message::Internal(error.to_string());
    csv.write_record(
        [
            "organizer.csv.date",
            "organizer.expense.number",
            "organizer.expense.currency",
            "organizer.expense.amount",
        ]
        .into_iter()
        .chain(notes.then_some("organizer.note"))
        .map(|key| nsh_core::t!(key)),
    )
    .map_err(failed)?;
    for row in lines(rows, notes) {
        csv.write_record(
            [row.date, row.number, row.currency, row.amount]
                .into_iter()
                .chain(row.note)
                .map(cell),
        )
        .map_err(failed)?;
    }
    let data = csv
        .into_inner()
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(NewAttachment {
        name: nsh_core::t!("office.claim.file"),
        mime_type: "text/csv".to_owned(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(data)),
    })
}
