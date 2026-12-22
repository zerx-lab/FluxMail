//! What became of a sent message, and what a delivery notice or read receipt
//! says when it is itself the message being read.

use std::rc::Rc;

use fluxmail_proto::{
    DeliveryAction, MessageId, MessageSummary, ReceiptDisposition, ReceiptKind, Report,
    ReportRecipient,
};
use nsh_core::prelude::*;

use super::{
    BodyHandle,
    stack::{Kind, Notice, Weight},
};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    store::Store,
    ui::{
        self, ButtonSize, Icon, Variant,
        reader::security::{Tone, fine_print, notice, notice_actions, outcome_row, warning},
    },
};

/// The last word on one recipient.
#[derive(Clone, PartialEq)]
struct Outcome {
    address: String,
    result: &'static str,
    tone: Tone,
    icon: Icon,
    /// A receipt outranks the notice that the message merely arrived.
    receipt: bool,
    detail: Option<SharedString>,
}

/// The results of the message: those others reported about it when `sent`
/// holds, its own when it is a report. Nothing shows until there is one.
pub(super) fn outcomes(
    store: Store,
    id: MessageId,
    body: BodyHandle,
    selected: Memo<Option<Rc<MessageSummary>>>,
    sent: impl Fn() -> bool + Copy + 'static,
) -> Notice {
    let own = computed(move || {
        body.with(|body| {
            body.filter(|body| body.id == id)
                .and_then(|body| body.report.as_deref())
                .map(|report| summarize(std::slice::from_ref(report)))
        })
    });
    // Its source is here once the body is: no second download.
    let ready = computed(move || {
        sent() && body.with(|body| body.is_some_and(|body| body.id == id && body.report.is_none()))
    });
    // Every recipient is a search of its own: beyond a few, only on request.
    let everyone = signal(false);
    let about = resource(
        move || ready.get().then(|| everyone.get()),
        move |everyone, _| {
            let message = selected.with_untracked(Clone::clone);
            // A summary leaves the blind copies out.
            let blind = untracked(|| {
                body.with(|body| {
                    body.map_or_else(Vec::new, |body| {
                        body.bcc.iter().map(|bcc| bcc.address.clone()).collect()
                    })
                })
            });
            async move {
                match message {
                    Some(message) => {
                        store
                            .reports_about(&message, blind, everyone)
                            .await
                            .map(|found| {
                                let rows = summarize(&found.reports);
                                let unchecked = found
                                    .unchecked
                                    .iter()
                                    .filter(|address| {
                                        !rows
                                            .iter()
                                            .any(|row| row.address.eq_ignore_ascii_case(address))
                                    })
                                    .count();
                                (rows, unchecked)
                            })
                    }
                    None => Ok((Vec::new(), 0)),
                }
            }
        },
    );
    let weight = move || {
        let of = |rows: &[Outcome], otherwise| {
            if rows.iter().any(|row| row.tone == Tone::Alert) {
                Weight::Problem
            } else {
                otherwise
            }
        };
        if let Some(weight) = own.with(|rows| {
            rows.as_ref()
                .map(|rows| (!rows.is_empty()).then(|| of(rows, Weight::Offer)))
        }) {
            return weight;
        }
        if !ready.get() {
            return None;
        }
        if about.with_error(|error| error.is_some()) {
            return Some(Weight::Offer);
        }
        about.with(|found| {
            let (rows, unchecked) = found?;
            (!rows.is_empty() || *unchecked > 0).then(|| of(rows, Weight::Fact))
        })
    };
    let view = move || {
        dynamic(move || {
            if let Some(rows) = own.get() {
                return results("mail.reader.outcome.report_title", rows, None);
            }
            if !ready.get() {
                return None;
            }
            if about.with_error(|error| error.is_some()) {
                return Some(
                    notice(
                        Tone::Quiet,
                        Icon::CircleAlert,
                        tr("mail.reader.outcome.failed"),
                        fine_print(move || {
                            about.with_error(|error| error.map(|e| e.text()).unwrap_or_default())
                        }),
                        notice_actions().child(
                            ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                                .on_press(move || about.refetch()),
                        ),
                    )
                    .into_element(),
                );
            }
            let (rows, unchecked) = about.with(|found| found.cloned().unwrap_or_default());
            let rest = (unchecked > 0).then(|| {
                view()
                    .gap_1p5()
                    .child(fine_print(move || match unchecked {
                        1 => nsh_core::t!("mail.reader.outcome.unchecked_one"),
                        count => nsh_core::t!("mail.reader.outcome.unchecked_many", count = count),
                    }))
                    .child((!everyone.get()).then(|| {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("mail.reader.outcome.check_rest"),
                        )
                        .self_start()
                        .disabled(move || about.loading())
                        .on_press(move || everyone.set(true))
                    }))
            });
            results("mail.reader.outcome.title", rows, rest)
        })
    };
    Notice::new(Kind::Outcome, weight, view)
}

/// `rest` tells of the recipients nothing is known about.
fn results(title: &'static str, rows: Vec<Outcome>, rest: Option<View>) -> Option<AnyElement> {
    if rows.is_empty() && rest.is_none() {
        return None;
    }
    let tone = if rows.iter().any(|row| row.tone == Tone::Alert) {
        Tone::Alert
    } else {
        Tone::Quiet
    };
    Some(
        notice(
            tone,
            if tone == Tone::Alert {
                Icon::CircleAlert
            } else {
                Icon::MailCheck
            },
            tr(title),
            view()
                .pt_1()
                .gap_1p5()
                .children(rows.into_iter().map(|row| {
                    outcome_row(
                        row.tone,
                        row.icon,
                        row.address.into(),
                        tr(row.result),
                        row.detail,
                    )
                }))
                .child(rest),
            view(),
        )
        .test_id("reader-outcome")
        .when(tone == Tone::Alert, warning)
        .into_element(),
    )
}

/// One line per address, from `reports` in the order they were made.
fn summarize(reports: &[Report]) -> Vec<Outcome> {
    let mut rows = Vec::<Outcome>::new();
    for recipient in reports.iter().flat_map(|report| &report.recipients) {
        let Some(next) = outcome(recipient) else {
            continue;
        };
        match rows
            .iter_mut()
            .find(|row| row.address.eq_ignore_ascii_case(&next.address))
        {
            Some(row) if row.receipt && !next.receipt => {}
            Some(row) => *row = next,
            None => rows.push(next),
        }
    }
    rows
}

fn outcome(recipient: &ReportRecipient) -> Option<Outcome> {
    let (result, tone, icon) = match (&recipient.disposition, recipient.action) {
        (Some(disposition), _) => read(disposition),
        (None, Some(action)) => delivery(action),
        (None, None) => return None,
    };
    let mut facts = Vec::new();
    if recipient.action == Some(DeliveryAction::Delayed)
        && let Some(until) = recipient.retry_until.and_then(ui::message_date)
    {
        facts.push(nsh_core::t!(
            "mail.reader.outcome.retry_until",
            time = until.as_ref()
        ));
    }
    if matches!(
        recipient.action,
        Some(DeliveryAction::Failed | DeliveryAction::Delayed)
    ) {
        // The diagnostic repeats the status code.
        let said = recipient.diagnostic.as_ref().or(recipient.status.as_ref());
        facts.extend(said.map(|said| clean_invisible_text(said)));
    }
    Some(Outcome {
        address: recipient
            .original_recipient
            .as_ref()
            .unwrap_or(&recipient.address)
            .clone(),
        result,
        tone,
        icon,
        receipt: recipient.disposition.is_some(),
        detail: (!facts.is_empty()).then(|| facts.join("\n").into()),
    })
}

fn delivery(action: DeliveryAction) -> (&'static str, Tone, Icon) {
    match action {
        DeliveryAction::Failed => (
            "mail.reader.outcome.not_delivered",
            Tone::Alert,
            Icon::CircleAlert,
        ),
        DeliveryAction::Delayed => ("mail.reader.outcome.delayed", Tone::Quiet, Icon::Clock),
        DeliveryAction::Delivered => ("mail.reader.outcome.delivered", Tone::Quiet, Icon::Check),
        DeliveryAction::Relayed => ("mail.reader.outcome.relayed", Tone::Quiet, Icon::Check),
        DeliveryAction::Expanded => ("mail.reader.outcome.expanded", Tone::Quiet, Icon::Check),
    }
}

fn read(disposition: &ReceiptDisposition) -> (&'static str, Tone, Icon) {
    match disposition.kind {
        // Sent without its recipient's decision, it proves arrival alone.
        ReceiptKind::Displayed if disposition.automatic => {
            ("mail.reader.outcome.arrived", Tone::Quiet, Icon::Check)
        }
        ReceiptKind::Displayed => ("mail.reader.outcome.read", Tone::Quiet, Icon::MailCheck),
        ReceiptKind::Dispatched => ("mail.reader.outcome.dispatched", Tone::Quiet, Icon::Check),
        ReceiptKind::Processed => ("mail.reader.outcome.processed", Tone::Quiet, Icon::Check),
        ReceiptKind::Deleted => ("mail.reader.outcome.deleted", Tone::Quiet, Icon::Close),
        ReceiptKind::Denied => ("mail.reader.outcome.denied", Tone::Quiet, Icon::Close),
        ReceiptKind::Failed => (
            "mail.reader.outcome.receipt_failed",
            Tone::Quiet,
            Icon::CircleAlert,
        ),
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::ReportKind;

    use super::*;

    fn about(
        address: &str,
        action: Option<DeliveryAction>,
        disposition: Option<ReceiptKind>,
    ) -> Report {
        Report {
            kind: if disposition.is_some() {
                ReportKind::Receipt
            } else {
                ReportKind::Delivery
            },
            reporter: None,
            original_message_id: None,
            original_envelope_id: None,
            recipients: vec![ReportRecipient {
                address: address.to_owned(),
                original_recipient: None,
                action,
                status: None,
                diagnostic: None,
                remote_server: None,
                retry_until: None,
                disposition: disposition.map(|kind| ReceiptDisposition {
                    kind,
                    automatic: false,
                    automatic_action: false,
                    modifiers: Vec::new(),
                }),
            }],
        }
    }

    #[test]
    fn the_last_word_on_each_recipient_wins_and_a_receipt_outranks_delivery() {
        let rows = summarize(&[
            about("ada@example.org", Some(DeliveryAction::Delayed), None),
            about("ada@example.org", None, Some(ReceiptKind::Displayed)),
            about("Ada@example.org", Some(DeliveryAction::Delivered), None),
            about("bob@example.org", Some(DeliveryAction::Delayed), None),
            about("bob@example.org", Some(DeliveryAction::Failed), None),
        ]);
        let results: Vec<_> = rows.iter().map(|row| row.result).collect();
        assert_eq!(
            results,
            [
                "mail.reader.outcome.read",
                "mail.reader.outcome.not_delivered"
            ]
        );
    }
}
