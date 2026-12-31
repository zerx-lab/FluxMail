//! On-demand review of two explicitly selected local documents.
use std::rc::Rc;

use fluxmail_proto::{ArchivedId, AttachmentRef, LocalAttachmentPreview};
use nsh_core::prelude::*;

use super::Center;
use crate::{
    attachment_preview::paragraphs::{Change, compare},
    i18n::tr,
    mail_security::{clean_invisible_text, sanitize_filename},
    store::Message,
    ui::{self, Variant},
};

const CHANGED: Message = Message::Label("attachments.compare.changed");

#[derive(PartialEq)]
struct Source {
    file: AttachmentRef,
    name: String,
    origin: String,
}

#[derive(PartialEq)]
struct Review {
    earlier: Source,
    later: Source,
    changes: Vec<Change>,
}

async fn read(center: Center) -> Result<Rc<Review>, Message> {
    let Some(((files, 0), messages)) = center.gather_local().await else {
        return Err(CHANGED);
    };
    if files.len() != 2 {
        return Err(CHANGED);
    }
    let mut remaining = LocalAttachmentPreview::BATCH_BYTES;
    let mut pair = Vec::new();
    for (id, generation, file) in files {
        if ArchivedId::of(id).is_some() {
            return Err(Message::Label("attachments.versions.local"));
        }
        let mail = messages.get(&id).ok_or(CHANGED)?;
        let item = Source {
            file: AttachmentRef {
                message: id,
                generation,
                part: file.part.clone(),
            },
            name: sanitize_filename(
                file.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            )
            .name,
            origin: format!(
                "{} · {} · {}",
                ui::message_date(mail.date).unwrap_or_default(),
                center.store.folder_account_address(mail.account),
                clean_invisible_text(&mail.subject)
            ),
        };
        let paragraphs = center
            .actions
            .local_paragraphs(item.file.clone(), file, &mut remaining)
            .await?;
        pair.push((mail.date, item, paragraphs));
    }
    pair.sort_by_key(|(date, _, _)| *date);
    let [(_, earlier, before), (_, later, after)] =
        <[_; 2]>::try_from(pair).map_err(|_| CHANGED)?;
    let changes = blocking(move || compare(&before, &after))
        .await
        .map_err(|e| Message::Internal(e.to_string()))?;
    if !center
        .store
        .attachment_selection_current(vec![earlier.file.clone(), later.file.clone()])
        .await?
    {
        return Err(CHANGED);
    }
    Ok(Rc::new(Review {
        earlier,
        later,
        changes,
    }))
}

pub(super) fn dialog(center: Center) -> impl IntoElement {
    ui::defer_form_sync();
    let close = move || center.versions.set(false);
    let snapshot = stored(
        center
            .display
            .with_untracked(|d| d.choices.selection.clone()),
    );
    let reader = resource(|| Some(()), move |_, _| read(center));
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
        )
        .child(ui::dialog_header(tr("attachments.versions.open"), close))
        .child(dynamic(move || {
            let changed = center
                .display
                .with(|d| snapshot.with(|initial| initial != &d.choices.selection));
            if let Some(error) = if changed {
                Some(CHANGED)
            } else {
                reader.error()
            } {
                return view()
                    .px_4()
                    .py_3()
                    .child(ui::inline_error(move || error.text()))
                    .into_element();
            }
            if let Some(result) = reader.get() {
                return untracked(|| review(center, result).into_element());
            }
            ui::loading_state("attachments.compare.working").into_element()
        }));
    ui::modal(
        tr("attachments.versions.open"),
        px(720.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn review(center: Center, review: Rc<Review>) -> impl IntoElement {
    let count = review.changes.len();
    let added = review.changes.iter().filter(|change| change.added).count();
    let review = stored(review);
    let reverse = signal(false);
    let owner = Owner::current();
    let failed = signal(false);
    let source = move |later: bool| {
        let item = move || review.with(|r| if later { &r.later } else { &r.earlier }.file.clone());
        let open = move || {
            let file = item();
            let message = file.message;
            spawn(async move {
                let current = center.store.attachment_selection_current(vec![file]).await;
                if owner.is_live() {
                    if matches!(current, Ok(true)) {
                        center.versions.set(false);
                        center.nav.open_attachment_message(message);
                    } else {
                        failed.set(true);
                    }
                }
            });
        };
        let name = move || {
            let name = review.with(|r| if later { &r.later } else { &r.earlier }.name.clone());
            if reverse.get() == later {
                nsh_core::t!("attachments.versions.before", name = name)
            } else {
                nsh_core::t!("attachments.versions.after", name = name)
            }
        };
        let origin =
            move || review.with(|r| if later { &r.later } else { &r.earlier }.origin.clone());
        ui::organizer_row(
            name,
            origin,
            || nsh_core::t!("attachments.versions.original"),
            || false,
            || false,
        )
        .on_press(open)
    };
    let list = nsh_core::element::list(
        move || count,
        move |at| {
            let change = computed(move || review.with(|r| r.changes.get(at.index()).cloned()));
            let label = move || {
                change.with(|item| {
                    item.as_ref()
                        .map(|row| {
                            nsh_core::t!(
                                if row.added == reverse.get() {
                                    "attachments.versions.removed"
                                } else {
                                    "attachments.versions.added"
                                },
                                number = row.number
                            )
                        })
                        .unwrap_or_default()
                })
            };
            view()
                .px_5()
                .py_2()
                .gap_1()
                .child(ui::group_heading(label))
                .child(ui::note(move || {
                    change.with(|c| c.as_ref().map(|r| r.text.clone()).unwrap_or_default())
                }))
        },
    )
    .test_id("attachment-version-changes")
    .estimated_item_size(px(66.0))
    .flex_1()
    .min_h(px(0.0));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(view().px_3().flex_row().child(source(false)))
        .child(view().px_3().flex_row().child(source(true)))
        .child(
            view()
                .px_5()
                .py_2()
                .gap_1()
                .child(ui::note(tr("attachments.versions.scope")))
                .child(ui::group_heading(move || {
                    let additions = if reverse.get() { count - added } else { added };
                    if count == 0 {
                        nsh_core::t!("attachments.versions.same")
                    } else {
                        nsh_core::t!(
                            "attachments.versions.summary",
                            added = additions,
                            removed = count - additions
                        )
                    }
                }))
                .child(when(failed, || {
                    ui::inline_error(tr("attachments.compare.changed"))
                })),
        )
        .child(list)
        .child(ui::dialog_footer(
            view().flex_row().flex_1().justify_end().gap_2().child(
                ui::button(Variant::Outline, tr("attachments.versions.swap"))
                    .on_press(move || reverse.update(|value| *value = !*value)),
            ),
        ))
}
