//! Pick only from the reviewed, local claim. Selection is opt-in for
//! each MIME part, even when two receipts have the same attachment name.

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{AccountId, Attachment, AttachmentRef, ExpenseStatus, Query, Response};
use nsh_core::prelude::*;

use crate::{
    attachment_transfer::{ImportTarget, SourceCheck, Transfer},
    i18n::tr,
    mail_security::{clean_invisible_text, format_file_size, sanitize_filename},
    nav::ReceiptSource,
    pages::records,
    store::{Message, Store, use_store},
    ui::{self, Variant},
};

pub(super) type Sources = (AccountId, Stored<Rc<[ReceiptSource]>>);
// Index within this immutable MIME generation, never within a viewport.
type Key = (fluxmail_proto::MessageId, u64, usize);
type Selected = Signal<HashSet<Key>>;
const CHANGED: Message = Message::Label("office.originals.changed");

#[derive(PartialEq)]
struct Choice {
    receipt: usize,
    index: usize,
    source: AttachmentRef,
    file: Attachment,
    attached: bool,
}

impl Choice {
    fn key(&self) -> Key {
        (self.source.message, self.source.generation, self.index)
    }
}

#[derive(Default, PartialEq)]
struct Listing {
    choices: Vec<Choice>,
    missing: usize,
    unbound: bool,
}

async fn current(store: Store, source: &ReceiptSource, account: AccountId) -> bool {
    let id = source.message;
    if !store
        .message_summary(id)
        .await
        .is_ok_and(|mail| mail.account == account && mail.id == id && mail.date == source.date)
    {
        return false;
    }
    let Some(bundle) = store
        .message_record(id)
        .await
        .ok()
        .and_then(|record| record.expense)
    else {
        return false;
    };
    if source.invoice_count != 1 + bundle.additional.len() {
        return false;
    }
    let mut matches = bundle.lines().filter(|line| {
        let mut receipt = line.standalone();
        if !source.notes_included {
            receipt.note.clear();
        }
        // A new claim is for pending expenses only. On an explicit
        // supplement the user may already have recorded the submission.
        // Do not relax any identity, amount or original-file check.
        if source.supplement && receipt.status == ExpenseStatus::Submitted {
            receipt.status = ExpenseStatus::Pending;
        }
        receipt.status == ExpenseStatus::Pending && receipt == source.receipt
    });
    matches.next().is_some() && matches.next().is_none()
}

async fn load(
    store: Store,
    target: ImportTarget,
    (account, sources): Sources,
) -> Result<Rc<Listing>, Message> {
    if target.sender.with(|sender| sender.account) != account {
        return Err(Message::Label("office.originals.account"));
    }
    let mut listing = Listing::default();
    let mut seen = HashSet::new();
    for (receipt, source) in sources.get().iter().enumerate() {
        if !current(store, source, account).await {
            return Err(CHANGED);
        }
        let links = &source.receipt.originals;
        if source.invoice_count > 1 && links.is_empty() {
            listing.unbound = true;
            continue;
        }
        let message = source.message;
        let Response::LocalMessageFiles(group) = store
            .query_raw(Query::LocalMessageFiles { account, message })
            .await
            .map_err(|_| Message::MailOperation)?
        else {
            return Err(Message::MailOperation);
        };
        let Some(group) = group else {
            listing.missing += 1;
            continue;
        };
        let summary = group.group.message;
        if summary.id != message || summary.account != account || summary.date != source.date {
            return Err(CHANGED);
        }
        let mut found = 0;
        for (index, file) in group.group.attachments.into_iter().enumerate() {
            if file.inline || !group.matched.contains(&file.part) {
                continue;
            }
            let key = AttachmentRef {
                message,
                generation: group.generation,
                part: file.part.clone(),
            };
            if !links.is_empty() && !links.iter().any(|link| link.source.as_ref() == Some(&key)) {
                continue;
            }
            found += 1;
            if !seen.insert(key.clone()) {
                continue;
            }
            let attached = target.existing.with(|existing| {
                existing
                    .iter()
                    .any(|(id, part)| *id == message && part == &file.part)
            });
            listing.choices.push(Choice {
                receipt,
                index,
                source: key,
                file,
                attached,
            });
        }
        if found < links.len() {
            listing.unbound = true;
        } else if found == 0 {
            listing.missing += 1;
        }
    }
    Ok(Rc::new(listing))
}

fn choice(
    item: &Choice,
    source: &ReceiptSource,
    selected: Selected,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> AnyElement {
    let key = item.key();
    let added = item.attached;
    let row = item.receipt + 1;
    let index = item.index + 1;
    let safe = sanitize_filename(
        item.file.name.as_deref(),
        &nsh_core::t!("mail.reader.attachment_unnamed"),
    );
    let name = safe.name;
    let label = name.clone();
    let receipt = &source.receipt;
    let number = clean_invisible_text(&receipt.number).replace(char::is_control, " ");
    let number = if number.trim().is_empty() {
        nsh_core::t!("office.claim.no_number")
    } else {
        number
    };
    let info = nsh_core::t!(
        "office.originals.info",
        row = row,
        number = number,
        currency = receipt.currency.clone(),
        amount = records::amount_text(receipt.hundredths.unwrap_or_default())
    );
    let status = if added {
        "office.originals.already"
    } else if item.file.location.is_local() {
        "office.originals.local"
    } else {
        "office.originals.download"
    };
    let detail = nsh_core::t!(
        "office.originals.where",
        index = index,
        size = format_file_size(item.file.size),
        source = tr(status)()
    );
    let check = ui::selection_box(
        "receipt-file-check",
        move || {
            nsh_core::t!(
                "office.originals.choose",
                row = row,
                index = index,
                name = label.clone()
            )
        },
        move || added || selected.with(|items| items.contains(&key)),
        || false,
        move || {
            if !added && !untracked(disabled) {
                selected.update(|items| {
                    if !items.remove(&key) {
                        items.insert(key);
                    }
                });
            }
        },
    )
    .disabled(move || added || disabled());
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .py_2()
        .child(check)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(ui::caption(info))
                .child(ui::group_heading(name))
                .child(ui::note(detail))
                .child(
                    safe.spoofed
                        .then(|| ui::caution(tr("office.originals.spoofed"))),
                ),
        )
        .into_element()
}

pub(super) fn picker(mut target: ImportTarget, sources: Sources) -> impl IntoElement + use<> {
    let store = use_store();
    store.notifications().defer_sync();
    let (account, receipts) = sources;
    let check: SourceCheck = Rc::new(move |id| {
        let rows = receipts.get();
        Box::pin(async move {
            let mut present = false;
            for row in rows.iter().filter(|row| row.message == id) {
                if !current(store, row, account).await {
                    return false;
                }
                present = true;
            }
            present
        })
    });
    target.check = Some(stored(check));
    let transfer = Transfer::new(Some(target));
    let selected = signal(HashSet::new());
    let listing = resource(|| Some(()), move |(), _| load(store, target, sources));
    let disabled = move || transfer.busy() || listing.loading() || listing.error().is_some();
    let close = move || {
        if untracked(|| transfer.busy()) {
            transfer.cancel();
        } else {
            (target.close.get())();
        }
    };
    let add = move || {
        if untracked(disabled) {
            return;
        }
        let Some(rows) = listing.get() else { return };
        let files = selected.with_untracked(|selected| {
            rows.choices
                .iter()
                .filter(|item| !item.attached && selected.contains(&item.key()))
                .map(|item| {
                    (
                        item.source.message,
                        item.source.generation,
                        item.file.clone(),
                    )
                })
                .collect()
        });
        transfer.start(files);
    };
    let title = tr("office.originals.title");
    let body = ui::dialog_body()
        .flex_1()
        .min_h(px(0.0))
        .gap_2()
        .child(ui::caption(target.sender.with(|sender| sender.address.clone())).truncate())
        .child(ui::note(tr("office.originals.hint")))
        .child(dynamic(move || {
            if listing.loading() {
                return Some(ui::loading_banner("mail.loading").into_element());
            }
            if let Some(error) = listing.error() {
                return Some(ui::inline_error(error.text()).into_element());
            }
            let rows = listing.get()?;
            if rows.choices.is_empty() {
                return Some(
                    ui::note(tr(if rows.unbound {
                        "finance.invoice.no_binding"
                    } else {
                        "office.originals.empty"
                    }))
                    .into_element(),
                );
            }
            let missing = rows.missing;
            let unbound = rows.unbound;
            let rows = stored(rows);
            Some(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(unbound.then(|| ui::caution(tr("finance.invoice.no_binding"))))
                    .child((missing > 0).then(|| {
                        ui::note(move || nsh_core::t!("office.originals.unknown", count = missing))
                    }))
                    .child(
                        nsh_core::element::list(
                            move || rows.with(|rows| rows.choices.len()),
                            move |at| {
                                dynamic(move || {
                                    rows.with(|rows| {
                                        let item = rows.choices.get(at.index())?;
                                        receipts.with(|sources| {
                                            Some(choice(
                                                item,
                                                sources.get(item.receipt)?,
                                                selected,
                                                disabled,
                                            ))
                                        })
                                    })
                                })
                            },
                        )
                        .keys(move || {
                            rows.with(|rows| {
                                rows.choices
                                    .iter()
                                    .map(|item| item.source.clone())
                                    .collect::<Vec<_>>()
                            })
                        })
                        .estimated_item_size(px(88.0))
                        .flex_1()
                        .min_h(px(0.0)),
                    )
                    .into_element(),
            )
        }));
    let retry = ui::button(Variant::Outline, tr("common.retry"))
        .disabled(move || listing.loading() || transfer.busy())
        .on_press(move || {
            selected.set(HashSet::new());
            listing.refetch();
        });
    let confirm = ui::button(Variant::Primary, move || {
        nsh_core::t!("office.originals.add", count = selected.with(HashSet::len))
    })
    .test_id("receipt-files-add")
    .disabled(move || disabled() || selected.with(HashSet::is_empty))
    .on_press(add);
    ui::modal(
        title,
        px(580.0),
        ui::ModalPlacement::Adaptive,
        close,
        view()
            .test_id("receipt-files")
            .min_h(px(0.0))
            .style_when(ui::is_compact, |v| v.flex_1())
            .style_when(
                || !ui::is_compact(),
                |v| v.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
            )
            .child(ui::dialog_header(title, close))
            .child(body)
            .child(ui::dialog_footer(retry).child(confirm))
            .child(transfer.modal()),
    )
}
