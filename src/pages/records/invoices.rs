//! Edit all independent invoices against the same message snapshot.
//! Switching invoice or selecting files never writes data or sends mail.

use super::{Fields, Kind, Records, amount_text};
use crate::{
    i18n::tr,
    mail_security::{format_file_size, sanitize_filename},
    store::{Message, Store},
    ui::{self, Icon, Variant},
};
use fluxmail_proto::{
    AccountId, AttachmentRef, Expense, ExpenseFile, ExpenseStatus, MessageId, MessageRecord, Query,
    Response,
};
use nsh_core::prelude::*;
use std::rc::Rc;

impl Fields {
    pub(super) fn load_invoice(self, index: usize, invoice: &Expense) {
        self.invoice.set(index);
        self.expense.set(invoice.status);
        self.number.set(invoice.number.clone());
        self.amount
            .set(invoice.hundredths.map(amount_text).unwrap_or_default());
        self.currency.set(invoice.currency.clone());
        self.note.set(invoice.note.clone());
        self.originals.set(invoice.originals.clone());
    }
}

#[derive(Clone, Copy)]
enum Edit {
    Previous,
    Next,
    Add,
    Remove,
}

pub(super) fn controls(
    state: Records,
    account: AccountId,
    message: MessageId,
    fields: Fields,
    draft: Signal<MessageRecord>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
) -> (impl IntoElement, impl IntoElement) {
    let count =
        move || draft.with(|row| row.expense.as_ref().map_or(1, |e| e.additional.len() + 1));
    let edit = move |action| {
        if busy.get_untracked() || !untracked(|| state.matches_mailbox()) {
            return;
        }
        let mut record = if matches!(action, Edit::Remove) {
            draft.get_untracked()
        } else {
            match fields.record(draft.get_untracked(), Kind::Expense, false) {
                Ok(record) => record,
                Err(reason) => {
                    error.set(Some(reason));
                    return;
                }
            }
        };
        let Some(bundle) = record.expense.as_mut() else {
            return;
        };
        let here = fields.invoice.get_untracked();
        let index = match action {
            Edit::Previous => here.saturating_sub(1),
            Edit::Next => here + 1,
            Edit::Add => {
                if bundle.additional.len() + 1 >= Expense::MAX_LINES {
                    return;
                }
                bundle.additional.push(Expense::default());
                bundle.additional.len()
            }
            Edit::Remove => {
                if bundle.additional.is_empty() || here > bundle.additional.len() {
                    return;
                }
                if here == 0 {
                    let mut others = std::mem::take(&mut bundle.additional).into_iter();
                    let Some(mut first) = others.next() else {
                        return;
                    };
                    first.additional = others.collect();
                    *bundle = first;
                } else {
                    bundle.additional.remove(here - 1);
                }
                here.min(bundle.additional.len())
            }
        };
        let Some(line) = bundle.line(index) else {
            return;
        };
        let line = line.standalone();
        batch(|| {
            fields.load_invoice(index, &line);
            draft.set(record);
            error.set(None);
        });
    };
    let open = signal(false);
    let toolbar = view()
        .flex_row()
        .flex_wrap()
        .gap_1()
        .items_center()
        .child(
            ui::caption(move || {
                nsh_core::t!(
                    "finance.invoice.index",
                    index = fields.invoice.get() + 1,
                    count = count()
                )
            })
            .flex_1(),
        )
        .child(when(
            move || count() > 1,
            move || {
                view()
                    .flex_row()
                    .gap_1()
                    .child(
                        ui::icon_button(Icon::ChevronLeft, "finance.invoice.prev")
                            .disabled(move || busy.get() || fields.invoice.get() == 0)
                            .on_press(move || edit(Edit::Previous)),
                    )
                    .child(
                        ui::icon_button(Icon::ChevronRight, "finance.invoice.next")
                            .disabled(move || busy.get() || fields.invoice.get() + 1 >= count())
                            .on_press(move || edit(Edit::Next)),
                    )
                    .child(
                        ui::icon_button(Icon::Trash, "finance.invoice.remove")
                            .disabled(busy)
                            .on_press(move || edit(Edit::Remove)),
                    )
            },
        ))
        .child(
            ui::icon_button(Icon::Plus, "finance.invoice.add")
                .disabled(move || busy.get() || count() >= Expense::MAX_LINES)
                .on_press(move || edit(Edit::Add)),
        )
        .child(
            ui::icon_button(Icon::Paperclip, "finance.invoice.bind")
                .disabled(busy)
                .on_press(move || open.set(true)),
        );
    let same = move || {
        let key = fields.number.with(|v| Expense::number_key(v));
        !key.is_empty()
            && fields.expense.get() != ExpenseStatus::Ignored
            && draft.with(|row| {
                row.expense.as_ref().is_some_and(|bundle| {
                    bundle.lines().enumerate().any(|(i, line)| {
                        i != fields.invoice.get()
                            && line.status != ExpenseStatus::Ignored
                            && Expense::number_key(&line.number) == key
                    })
                })
            })
    };
    let detail = view()
        .gap_1()
        .child(toolbar)
        .child(when(
            move || count() > 1,
            || ui::note(tr("finance.invoice.hint")),
        ))
        .child(when(same, || ui::caution(tr("finance.invoice.repeated"))))
        .child(when(
            move || fields.originals.with(|v| !v.is_empty()),
            move || {
                ui::caption(move || {
                    fields.originals.with(|v| {
                        nsh_core::t!(
                            "finance.invoice.links",
                            count = v.len(),
                            names = v
                                .iter()
                                .map(|f| f.name.as_str())
                                .collect::<Vec<_>>()
                                .join(" · ")
                        )
                    })
                })
                .truncate()
            },
        ));
    let dialog = when(
        move || open.get(),
        move || {
            picker(state, account, message, fields.originals, move || {
                open.set(false)
            })
        },
    );
    (detail, dialog)
}

#[derive(Clone, PartialEq)]
struct File {
    link: ExpenseFile,
    detail: String,
    available: bool,
}

async fn local(
    store: Store,
    account: AccountId,
    message: MessageId,
    held: Vec<ExpenseFile>,
) -> Result<Rc<Vec<File>>, Message> {
    let Response::LocalMessageFiles(group) = store
        .query_raw(Query::LocalMessageFiles { account, message })
        .await
        .map_err(|_| Message::MailOperation)?
    else {
        return Err(Message::MailOperation);
    };
    let mut available = Vec::new();
    if let Some(group) = group {
        if group.group.message.id != message || group.group.message.account != account {
            return Err(Message::Conflict);
        }
        for (i, file) in group.group.attachments.into_iter().enumerate() {
            if file.inline || !group.matched.contains(&file.part) {
                continue;
            }
            let name = sanitize_filename(
                file.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            )
            .name;
            let size = format_file_size(file.size);
            let source = Some(AttachmentRef {
                message,
                generation: group.generation,
                part: file.part,
            });
            available.push(File {
                link: ExpenseFile { name, source },
                detail: nsh_core::t!("finance.invoice.part", index = i + 1, size = size),
                available: true,
            });
        }
    }
    let mut rows = held
        .into_iter()
        .filter(|item| !available.iter().any(|f| &f.link == item))
        .map(|link| File {
            link,
            detail: nsh_core::t!("finance.invoice.unavailable"),
            available: false,
        })
        .collect::<Vec<_>>();
    rows.extend(available);
    Ok(Rc::new(rows))
}

fn picker(
    state: Records,
    account: AccountId,
    message: MessageId,
    originals: Signal<Vec<ExpenseFile>>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let chosen = signal(originals.get_untracked());
    let scan = resource(
        || Some(()),
        move |(), _| local(state.store, account, message, originals.get_untracked()),
    );
    let disabled = move || !state.matches_mailbox() || scan.loading() || scan.error().is_some();
    let apply = move || {
        if !untracked(disabled) {
            originals.set(chosen.get_untracked());
            close();
        }
    };
    let title = tr("finance.invoice.bind");
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 490.0))),
        )
        .child(ui::dialog_header(title, close))
        .child(ui::dialog_body().child(ui::note(tr("finance.invoice.bind_hint"))))
        .child(dynamic(move || {
            if !state.matches_mailbox() {
                return ui::dialog_body()
                    .child(ui::inline_error(tr("organizer.scope_changed")))
                    .into_element();
            }
            if let Some(error) = scan.error() {
                return ui::dialog_body()
                    .child(ui::inline_error(error.text()))
                    .into_element();
            }
            if scan.loading() {
                return ui::loading_state("mail.loading").into_element();
            }
            let Some(files) = scan.get().filter(|v| !v.is_empty()) else {
                return ui::dialog_body()
                    .child(ui::note(tr("office.originals.empty")))
                    .into_element();
            };
            let rows = stored(files);
            nsh_core::element::list(
                move || rows.get().len(),
                move |at| {
                    let row = move || rows.get().get(at.index()).cloned();
                    let selected =
                        move || row().is_some_and(|item| chosen.with(|v| v.contains(&item.link)));
                    let locked = move || {
                        disabled()
                            || (!selected()
                                && (row().is_none_or(|item| !item.available)
                                    || chosen.with(|v| v.len() >= Expense::MAX_ORIGINALS)))
                    };
                    let toggle = move || {
                        if untracked(locked) {
                            return;
                        }
                        if let Some(item) = untracked(row) {
                            chosen.update(|v| {
                                if v.contains(&item.link) {
                                    v.retain(|old| old != &item.link);
                                } else {
                                    v.push(item.link);
                                }
                            });
                        }
                    };
                    let name = move || row().map(|f| f.link.name).unwrap_or_default();
                    view()
                        .flex_row()
                        .items_center()
                        .px_4()
                        .gap_2()
                        .py_2()
                        .child(
                            ui::selection_box(
                                "invoice-file-check",
                                move || {
                                    nsh_core::t!(
                                        "finance.invoice.choose",
                                        name = name(),
                                        index = at.index() + 1
                                    )
                                },
                                selected,
                                || false,
                                toggle,
                            )
                            .disabled(locked),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(ui::group_heading(name).truncate())
                                .child(ui::caption(move || {
                                    row().map(|f| f.detail).unwrap_or_default()
                                })),
                        )
                },
            )
            .estimated_item_size(px(66.0))
            .flex_1()
            .min_h(px(0.0))
            .test_id("invoice-file-list")
            .into_element()
        }))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(ui::caption(move || {
                    nsh_core::t!(
                        "finance.invoice.selected",
                        count = chosen.with(Vec::len),
                        max = Expense::MAX_ORIGINALS
                    )
                }))
                .child(view().flex_1())
                .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                .child(
                    ui::button(Variant::Primary, tr("finance.invoice.apply"))
                        .disabled(disabled)
                        .on_press(apply),
                ),
        ));
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
