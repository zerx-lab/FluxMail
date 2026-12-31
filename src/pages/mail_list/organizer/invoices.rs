//! Organizer pagination and edits are message-scoped. A report, claim
//! or export must operate on the actual invoice lines in that scope.

use fluxmail_proto::{Expense, ExpenseFilter, ExpenseStatus, OrganizerItem, OrganizerView};
use std::borrow::Cow;

pub(super) fn multiple(rows: &[OrganizerItem]) -> bool {
    rows.iter().any(|row| {
        row.record
            .expense
            .as_ref()
            .is_some_and(|e| !e.additional.is_empty())
    })
}

pub(super) fn matches(view: &OrganizerView, line: &Expense, count: u32) -> bool {
    match view {
        OrganizerView::Expenses(ExpenseFilter::Status(wanted)) => line.status == *wanted,
        OrganizerView::Expenses(ExpenseFilter::Duplicates) => {
            count > 0 && line.status != ExpenseStatus::Ignored
        }
        _ => line.status != ExpenseStatus::Ignored,
    }
}

/// Use the same invoice set for a list preview, amount and handoff.
pub(super) fn matching<'a>(
    source: &'a OrganizerItem,
    view: &'a OrganizerView,
) -> impl Iterator<Item = (&'a Expense, u32)> {
    source
        .record
        .expense
        .iter()
        .flat_map(Expense::lines)
        .zip(
            std::iter::once(source.expense_matches)
                .chain(source.additional_matches.iter().copied())
                .chain(std::iter::repeat(0)),
        )
        .filter(move |(line, count)| matches(view, line, *count))
}

pub(super) fn originals(line: &Expense) -> Option<String> {
    (!line.originals.is_empty()).then(|| {
        line.originals
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    })
}

/// Never clone another invoice, unrelated task or a conflict copy into
/// each line. The untouched originals remain the source of truth for CAS.
pub(super) fn rows<'a>(
    selected: &'a [OrganizerItem],
    view: &OrganizerView,
) -> Cow<'a, [OrganizerItem]> {
    if !multiple(selected) {
        return Cow::Borrowed(selected);
    }
    let mut invoices = Vec::new();
    for source in selected {
        let Some(bundle) = &source.record.expense else {
            invoices.push(source.clone());
            continue;
        };
        for (line, others) in matching(source, view) {
            let linked = originals(line);
            invoices.push(OrganizerItem {
                message: source.message.clone(),
                record: fluxmail_proto::MessageRecord {
                    expense: Some(line.standalone()),
                    ..Default::default()
                },
                expense_matches: others,
                additional_matches: Vec::new(),
                reminder: None,
                unsubscribe_requested_at: None,
                count: 1,
                unread: source.unread,
                bytes: source.bytes,
                unknown_sizes: source.unknown_sizes,
                file: if bundle.additional.is_empty() {
                    linked.or_else(|| source.file.clone())
                } else {
                    linked
                },
            });
        }
    }
    Cow::Owned(invoices)
}
