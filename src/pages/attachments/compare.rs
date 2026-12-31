//! Compare a snapshot, then change the selection only on explicit agreement.
//! The result order matches the current sort, even across unloaded pages.

use super::Center;
use crate::{
    i18n::tr,
    mail_security::{format_file_size, sanitize_filename},
    store::Message,
    ui::{self, Variant},
};
use fluxmail_proto::{AttachmentRef, MAX_COMPARE_FILES};
use nsh_core::prelude::*;
use std::{collections::HashMap, rc::Rc};

#[derive(Clone, PartialEq, Eq)]
struct File {
    source: AttachmentRef,
    name: String,
    origin: String,
    group: Option<usize>,
    skipped: bool,
}

#[derive(PartialEq, Eq)]
struct Review {
    files: Vec<File>,
    copies: usize,
    unchecked: usize,
    kept: HashMap<usize, AttachmentRef>,
}

async fn compare(center: Center) -> Result<Rc<Review>, Message> {
    let Some(((files, 0), messages)) = center.gather_local().await else {
        return Err(Message::Label("attachments.compare.changed"));
    };
    let mut rows = Vec::with_capacity(files.len());
    for (id, generation, file) in files {
        let message = messages
            .get(&id)
            .ok_or(Message::Label("attachments.compare.changed"))?;
        let account = center.store.folder_account_address(message.account);
        let size = format_file_size(file.size);
        let date = crate::pages::records::date_text(message.date);
        let subject = &message.subject;
        let name = sanitize_filename(
            file.name.as_deref(),
            &nsh_core::t!("mail.reader.attachment_unnamed"),
        )
        .name;
        rows.push(File {
            source: AttachmentRef {
                message: id,
                generation,
                part: file.part,
            },
            name,
            origin: format!("{size} · {date} · {account} · {subject}"),
            group: None,
            skipped: false,
        });
    }
    let report = center
        .store
        .compare_attachments(rows.iter().map(|row| row.source.clone()).collect())
        .await?;
    let mut kept = HashMap::new();
    let mut copies = 0;
    for (index, group) in report.identical.iter().enumerate() {
        if let Some(first) = group.first() {
            kept.insert(index, first.clone());
            copies += group.len().saturating_sub(1);
            for file in &mut rows {
                if group.contains(&file.source) {
                    file.group = Some(index);
                }
            }
        }
    }
    for file in &mut rows {
        file.skipped = report.unverified.contains(&file.source);
    }
    rows.sort_by_key(|file| (file.group.is_none(), file.group, !file.skipped));
    Ok(Rc::new(Review {
        files: rows,
        kept,
        copies,
        unchecked: report.unverified.len(),
    }))
}

pub(super) fn dialog(center: Center) -> impl IntoElement {
    ui::defer_form_sync();
    let close = move || center.comparing.set(false);
    let snapshot = stored(
        center
            .display
            .with_untracked(|d| d.choices.selection.clone()),
    );
    let over = snapshot.with(|selection| selection.count > MAX_COMPARE_FILES);
    let reader = resource(move || (!over).then_some(()), move |_, _| compare(center));
    let changed = move || {
        center
            .display
            .with(|d| snapshot.with(|selection| selection != &d.choices.selection))
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
        )
        .child(ui::dialog_title_when(
            tr("attachments.compare"),
            // The footer comes with the results.
            move || !over && !changed() && reader.error().is_none() && reader.get().is_some(),
            close,
        ))
        .child(dynamic(move || {
            let changed = changed();
            if over {
                return view()
                    .px_4()
                    .py_3()
                    .child(ui::note(|| {
                        nsh_core::t!("attachments.compare.limit", count = MAX_COMPARE_FILES)
                    }))
                    .into_element();
            }
            if changed {
                return view()
                    .px_4()
                    .py_3()
                    .child(ui::note(tr("attachments.compare.changed")))
                    .into_element();
            }
            if let Some(error) = reader.error() {
                return view()
                    .px_4()
                    .py_3()
                    .child(ui::inline_error(move || error.text()))
                    .into_element();
            }
            if let Some(report) = reader.get() {
                return untracked(|| results(center, report).into_element());
            }
            ui::loading_state("attachments.compare.working").into_element()
        }));
    ui::modal(
        tr("attachments.compare"),
        px(620.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn results(center: Center, report: Rc<Review>) -> impl IntoElement {
    let count = report.files.len();
    let checked = count.saturating_sub(report.unchecked);
    let unchecked = report.unchecked;
    let groups = report.kept.len();
    let copies = report.copies;
    let keep = signal(report.kept.clone());
    let report = stored(report);
    let close = move || center.comparing.set(false);
    let apply = move || {
        let kept = keep.get_untracked();
        center.display.update(|display| {
            let mut selection = display.choices.selection.clone();
            report.with(|review| {
                for file in &review.files {
                    let source = &file.source;
                    if let Some(chosen) = file.group.and_then(|group| kept.get(&group))
                        && chosen != source
                    {
                        selection.take(source.message, source.generation, &source.part);
                    }
                }
            });
            display.set_selection(selection);
        });
        close();
    };
    let list = nsh_core::element::list(
        move || count,
        move |at| {
            let row = computed(move || report.with(|report| report.files.get(at.index()).cloned()));
            let title = move || row.get().map(|file| file.name).unwrap_or_default();
            let origin = move || row.get().map(|file| file.origin).unwrap_or_default();
            let kept = move || {
                row.with(|row| {
                    row.as_ref().is_some_and(|file| {
                        file.group.is_some_and(|index| {
                            keep.with(|chosen| chosen.get(&index) == Some(&file.source))
                        })
                    })
                })
            };
            let status = move || {
                row.with(|row| match row {
                    Some(file) if file.skipped => nsh_core::t!("attachments.compare.skipped"),
                    _ if checked < 2 => nsh_core::t!("attachments.compare.readable"),
                    Some(File {
                        group: Some(index), ..
                    }) => nsh_core::t!(
                        if kept() {
                            "attachments.compare.keep"
                        } else {
                            "attachments.compare.other"
                        },
                        group = index + 1
                    ),
                    _ => nsh_core::t!("attachments.compare.unique"),
                })
            };
            let choose = move || {
                if let Some(File {
                    group: Some(group),
                    source,
                    ..
                }) = row.get_untracked()
                {
                    keep.update(|kept| {
                        kept.insert(group, source);
                    });
                }
            };
            view().px_3().flex_row().items_center().child(
                when(
                    move || row.with(|row| row.as_ref().is_some_and(|f| f.group.is_some())),
                    move || {
                        ui::organizer_row(title, origin, status, kept, || false).on_press(choose)
                    },
                )
                .otherwise(move || {
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .p_2()
                        .child(ui::caption(title).truncate())
                        .child(ui::caption(origin).truncate())
                        .child(ui::caption(status).truncate())
                }),
            )
        },
    )
    .keys(move || {
        report.with(|review| {
            review
                .files
                .iter()
                .map(|file| file.source.clone())
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(76.0))
    .flex_1()
    .min_h(px(0.0))
    .test_id("attachment-comparison");
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .px_4()
                .py_2()
                .gap_1()
                .child(ui::note(move || {
                    if checked < 2 {
                        return nsh_core::t!(
                            "attachments.compare.insufficient",
                            readable = checked,
                            count = count
                        );
                    }
                    nsh_core::t!(
                        "attachments.compare.summary",
                        checked = checked,
                        groups = groups,
                        copies = copies,
                        skipped = unchecked
                    )
                }))
                .child((checked >= 2).then(|| {
                    ui::caption(tr(if copies > 0 {
                        "attachments.compare.hint"
                    } else {
                        "attachments.compare.none"
                    }))
                }))
                .child((unchecked > 0).then(|| ui::caption(tr("attachments.compare.offline")))),
        )
        .child(list)
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(
                        Variant::Outline,
                        tr(if copies > 0 {
                            "common.cancel"
                        } else {
                            "common.close"
                        }),
                    )
                    .on_press(close),
                )
                .child((copies > 0).then(|| {
                    ui::button(Variant::Primary, tr("attachments.compare.apply")).on_press(apply)
                })),
        ))
}
