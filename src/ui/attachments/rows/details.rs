//! Availability labels and compact-screen file details.

use fluxmail_proto::{Attachment, AttachmentLocation};
use nsh_core::prelude::*;

use super::{Line, Place, Row, Rows};
use crate::i18n::tr;
use crate::mail_security::format_file_size;
use crate::ui::{ModalPlacement, dialog_body, dialog_header, list_date, modal};

pub(super) fn availability(row: &Row, file: &Attachment) -> &'static str {
    if matches!(row.line, Line::File { retained: true, .. }) {
        return "attachment_list.kept";
    }
    match file.location {
        AttachmentLocation::Remote => "attachment_list.online",
        AttachmentLocation::LocalMessage => "attachment_list.local_message",
        AttachmentLocation::Cached => "attachment_list.cached",
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Details {
    name: SharedString,
    person: SharedString,
    subject: SharedString,
    date: i64,
    size: String,
    status: &'static str,
}

pub(super) fn detail_modal(
    rows: Signal<impl Rows + 'static>,
    details: Signal<Option<Place>>,
    selecting: Signal<bool>,
) -> impl IntoElement {
    let current = computed(move || {
        let place = details.get()?;
        rows.with(|rows| {
            let row = rows.get(rows.position(&place)?)?;
            let file = row.file()?;
            Some(Details {
                name: row.file_name(),
                person: row.person(),
                subject: row.subject.clone(),
                date: row.date,
                size: format_file_size(row.bytes),
                status: availability(row, file),
            })
        })
    });
    effect(move || {
        if details.with(Option::is_some) && (!selecting.get() || current.with(Option::is_none)) {
            details.set(None);
        }
    });
    dynamic(move || {
        let Some(file) = current.get() else {
            return view().into_element();
        };
        let title = tr("attachment_list.details");
        let close = move || details.set(None);
        let content = dialog_body()
            .gap_3()
            .child(
                text(file.name)
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .selectable(true),
            )
            .child(text(file.subject).text_sm().selectable(true))
            .child(text(file.person).text_sm().selectable(true))
            .child(text(list_date(file.date)).text_sm())
            .child(text(file.size).text_sm().tabular_nums())
            .child(text(tr(file.status)).text_sm());
        modal(
            title,
            px(440.0),
            ModalPlacement::Center,
            close,
            view()
                .min_h(px(0.0))
                .child(dialog_header(title, close))
                .child(
                    scroll()
                        .flex_shrink(1.0)
                        .max_h(move || px((window().height.0 * 0.65).min(560.0)))
                        .child(content),
                ),
        )
        .into_element()
    })
}
