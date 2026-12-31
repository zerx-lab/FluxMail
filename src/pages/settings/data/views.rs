//! Move saved views without carrying messages, account logins or result
//! caches. Every action operates on the rows that were actually reviewed.
mod summary;

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{AccountId, ServerSettings};
use nsh_core::{element::ClipboardWrite, file_dialog::FileFilter, prelude::*};

use super::Picker;
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    store::{
        self, Message, Store,
        view_transfer::{Choice, Review, Target, View},
    },
    ui::{self, ButtonSize, Variant, reader::can_save_files},
};

fn file_filter() -> FileFilter {
    FileFilter::new(nsh_core::t!("data.views.format"), ["json"])
}

#[derive(Clone, Copy)]
struct Page {
    store: Store,
    picker: Picker,
    review: Signal<Option<Rc<Review>>>,
    outcome: Signal<Option<&'static str>>,
}

impl Page {
    fn open(self, request: impl Future<Output = Result<Option<Review>, Message>> + 'static) {
        self.outcome.set(None);
        self.picker.run(async move {
            if let Some(review) = request.await? {
                self.review.try_set(Some(Rc::new(review)));
            }
            Ok(())
        });
    }

    fn export(self, account: Option<AccountId>, epoch: Option<u64>) {
        self.open(async move {
            if account.map(|id| self.store.sender_epoch(id)) != epoch {
                return Err(Message::Label("data.views.changed"));
            }
            Review::export(self.store, account).await.map(Some)
        })
    }

    fn recover(self, id: AccountId, epoch: u64) {
        self.open(async move {
            if self.store.sender_epoch(id) != epoch {
                return Err(Message::Label("data.views.changed"));
            }
            Review::recover(self.store, id).await.map(Some)
        });
    }

    fn import(self) {
        self.open(async move {
            let path = file_dialog()
                .title(nsh_core::t!("data.views.open"))
                .button_label(nsh_core::t!("data.restore.choose"))
                .filter(file_filter())
                .open_file()
                .await
                .map_err(Message::Unavailable)?;
            match path {
                Some(path) => self.store.open_views(path).await.map(Some),
                None => Ok(None),
            }
        });
    }

    fn paste(self) {
        self.open(async move {
            let data = clipboard_text().await;
            let data = data.trim().trim_start_matches('\u{feff}');
            Review::import(self.store, data.as_bytes()).await.map(Some)
        });
    }
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let picker = Picker::new(store);
    let page = Page {
        store,
        picker,
        review: signal(None),
        outcome: signal(None),
    };
    let unavailable = move || picker.blocked() || store.accounts().is_empty();
    let current = computed(move || {
        page.review
            .with(|v| v.as_ref().is_some_and(|b| b.current(store)))
    });
    let chooser = dynamic(move || {
        let accounts = store.accounts();
        if accounts.is_empty() {
            return None;
        }
        let key = if can_save_files() {
            "data.views.save"
        } else {
            "data.views.copy"
        };
        let trigger = ui::menu_button(ButtonSize::Md, tr(key), tr(key));
        Some(
            ui::menu(trigger, true)
                .children(accounts.into_iter().map(move |account| {
                    let epoch = store.sender_epoch(account.id);
                    let address = account.address.to_string();
                    let delegate = match account.settings {
                        Some(ServerSettings::Jmap(settings)) => settings.account_id,
                        Some(ServerSettings::Graph(settings)) => {
                            settings.mailbox.map(|v| v.to_string())
                        }
                        _ => None,
                    };
                    let label = delegate.map_or_else(
                        || address.clone(),
                        |target| {
                            clean_invisible_text(&format!("{address} · {target}"))
                                .replace(char::is_control, " ")
                        },
                    );
                    ui::menu_item(
                        None,
                        move || label.clone(),
                        move || page.export(Some(account.id), Some(epoch)),
                    )
                    .disabled(unavailable)
                }))
                .child(
                    ui::menu_item(None, tr("data.views.all"), move || page.export(None, None))
                        .disabled(unavailable),
                ),
        )
    });
    let recover = dynamic(move || {
        let candidates: Vec<_> = store
            .accounts()
            .into_iter()
            .filter(|account| store.has_unbound_views(account))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let key = "data.views.previous";
        let trigger = ui::menu_button(ButtonSize::Md, tr(key), tr(key));
        Some(
            ui::menu(trigger, true).children(candidates.into_iter().map(move |account| {
                let epoch = store.sender_epoch(account.id);
                let label = account.address.to_string();
                ui::menu_item(
                    None,
                    move || label.clone(),
                    move || page.recover(account.id, epoch),
                )
                .disabled(unavailable)
            })),
        )
    });
    ui::section(
        tr("data.views.title"),
        view()
            .gap_3()
            .child(ui::note(tr("data.views.hint")))
            .child(dynamic(move || {
                page.outcome.get().map(|key| ui::caption(tr(key)))
            }))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(chooser)
                    .child(
                        ui::button(Variant::Outline, tr("data.views.open"))
                            .disabled(unavailable)
                            .on_press(move || page.import()),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("data.views.paste"))
                            .disabled(unavailable)
                            .on_press(move || page.paste()),
                    )
                    .child(recover),
            )
            .child(when(
                move || page.review.with(Option::is_none),
                move || picker.feedback(),
            ))
            .child(dynamic(move || {
                let review = page.review.get()?;
                if !current.get() {
                    let close = move || page.review.set(None);
                    return Some(
                        ui::modal(
                            tr("data.views.title"),
                            ui::DIALOG_WIDTH,
                            ui::ModalPlacement::Adaptive,
                            close,
                            view()
                                .test_id("views-dialog")
                                .child(ui::dialog_header(tr("data.views.title"), close))
                                .child(
                                    ui::dialog_body()
                                        .child(ui::inline_error(tr("data.views.changed"))),
                                ),
                        )
                        .into_element(),
                    );
                }
                Some(untracked(|| panel(page, review).into_element()))
            })),
    )
}

fn action(importing: bool) -> &'static str {
    if importing {
        "data.views.apply"
    } else if can_save_files() {
        "data.views.export"
    } else {
        "data.views.clipboard"
    }
}

async fn finish(
    store: Store,
    review: &Review,
    marked: &HashSet<usize>,
) -> Result<Option<&'static str>, Message> {
    let count = marked.len();
    let title = summary::mailbox(review.target());
    let detail = if review.importing {
        let replaced = review
            .choices
            .iter()
            .enumerate()
            .filter(|(i, row)| marked.contains(i) && row.previous.is_some())
            .count();
        nsh_core::t!(
            "data.views.apply_prompt",
            count = count,
            replaced = replaced
        )
    } else {
        let key = if can_save_files() {
            "data.views.export_prompt"
        } else {
            "data.views.copy_prompt"
        };
        nsh_core::t!(key, count = count)
    };
    if !ui::confirm_text(title, detail, action(review.importing)).await? {
        return Ok(None);
    }
    if review.importing {
        review.apply(store, marked).await?;
        return Ok(Some("data.views.applied"));
    }
    let json = review.encode(marked)?;
    if !can_save_files() {
        review.verify(store).await?;
        return match set_clipboard_text(json).await {
            ClipboardWrite::Failed => Err(Message::Label("data.views.copy_failed")),
            ClipboardWrite::Written => Ok(Some("data.views.copied")),
            ClipboardWrite::Requested => Ok(Some("data.views.requested")),
        };
    }
    let path = file_dialog()
        .title(nsh_core::t!("data.views.save"))
        .button_label(nsh_core::t!("data.backup.submit"))
        .file_name("fluxmail-views.json")
        .filter(file_filter())
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = path else {
        return Ok(None);
    };
    review.verify(store).await?;
    blocking(move || store::write_private(&path, json.as_bytes()))
        .await
        .map_err(|error| Message::Internal(error.to_string()))??;
    Ok(Some("data.views.saved"))
}

fn panel(page: Page, review: Rc<Review>) -> impl IntoElement {
    page.store.notifications().defer_sync();
    let importing = review.importing;
    let recovering = review.recovering();
    let uses_codes = review.choices.iter().any(summary::uses_codes);
    let title = if recovering {
        "data.views.previous_review"
    } else if importing {
        "data.views.review_import"
    } else {
        "data.views.review_export"
    };
    let label = summary::mailbox(review.target());
    let marked = signal(
        review
            .choices
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                (!recovering && row.previous.is_none() && row.selectable()).then_some(i)
            })
            .collect::<HashSet<_>>(),
    );
    let held = stored(review);
    let picker = page.picker;
    let blocked = move || picker.blocked();
    let close = move || {
        if !untracked(blocked) {
            page.review.set(None);
        }
    };
    let submit = move || {
        let chosen = marked.get_untracked();
        let review = held.get();
        if chosen.is_empty() {
            return;
        }
        picker.run(async move {
            if let Some(key) = finish(page.store, &review, &chosen).await? {
                page.review.try_set(None);
                if page.outcome.try_get().is_some() {
                    page.outcome.set(Some(key));
                } else {
                    page.store.notifications().done(nsh_core::t!(key));
                }
            }
            Ok(())
        });
    };
    let list = nsh_core::element::list(
        move || held.with(|v| v.choices.len()),
        move |at| {
            let item = move || held.with(|v| v.choices.get(at.index()).cloned());
            let name = move || item().map(|v| summary::title(&v.view)).unwrap_or_default();
            let criteria = move || {
                item()
                    .map(|v| {
                        if v.problem.is_some() {
                            nsh_core::t!("data.views.kept_local")
                        } else {
                            summary::describe(&v.view)
                        }
                    })
                    .unwrap_or_default()
            };
            let status = move || {
                item()
                    .map(|v| summary::status(&v, importing))
                    .unwrap_or_default()
            };
            let conflict = move || {
                item()
                    .is_some_and(|v| v.problem.is_some() || v.previous.is_some() && !v.unchanged())
            };
            let selected = move || marked.with(|ids| ids.contains(&at.index()));
            let choose = move |inspect: bool| {
                let Some(row) = untracked(item) else {
                    return;
                };
                if !row.selectable() && !inspect {
                    return;
                }
                let remove = untracked(selected);
                let index = at.index();
                let change = move || {
                    marked.update(|ids| {
                        if !ids.remove(&index) {
                            ids.insert(index);
                        }
                    })
                };
                if !inspect && (remove || row.previous.is_none()) {
                    change();
                    return;
                }
                picker.run(async move {
                    let title = summary::title(&row.view);
                    if let Some(key) = row.problem {
                        let detail = format!(
                            "{}\n{}",
                            nsh_core::t!(key),
                            nsh_core::t!("data.views.kept_local")
                        );
                        ui::confirm_text(title, detail, "common.close").await?;
                        return Ok(());
                    }
                    let detail = summary::describe(&row.view);
                    let old = row.previous.as_ref().filter(|_| !row.unchanged());
                    let detail = if let Some(existing) = old {
                        nsh_core::t!(
                            "data.views.compare",
                            before = summary::describe(existing),
                            after = detail
                        )
                    } else {
                        detail
                    };
                    let detail = if summary::uses_codes(&row) {
                        format!("{detail}\n\n{}", nsh_core::t!("data.views.codes"))
                    } else {
                        detail
                    };
                    let key = if row.unchanged() {
                        "common.close"
                    } else if remove {
                        "data.views.deselect"
                    } else if old.is_some() {
                        "data.views.replace"
                    } else {
                        "data.views.select"
                    };
                    if ui::confirm_text(title, detail, key).await?
                        && !row.unchanged()
                        && marked.try_get().is_some()
                    {
                        change();
                    }
                    Ok(())
                });
            };
            view()
                .items_center()
                .flex_row()
                .gap_2()
                .px_4()
                .child(
                    ui::selection_box(
                        "views-checkbox",
                        move || nsh_core::t!("data.views.choose", name = name()),
                        selected,
                        || false,
                        move || choose(false),
                    )
                    .disabled(move || blocked() || item().is_none_or(|v| !v.selectable())),
                )
                .child(
                    ui::organizer_row(name, criteria, status, selected, conflict)
                        .disabled(blocked)
                        .on_press(move || choose(true)),
                )
        },
    )
    .estimated_item_size(px(78.0))
    .flex_1()
    .min_h(px(0.0))
    .test_id("views-list");
    let content = view()
        .test_id("views-dialog")
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 660.0))),
        )
        .child(ui::dialog_header(tr(title), close))
        .child(
            scroll().min_h(px(0.0)).max_h(percentage(32.0)).child(
                ui::dialog_body()
                    .gap_1()
                    .child(ui::caption(label))
                    .child(ui::note(tr(if recovering {
                        "data.views.previous_hint"
                    } else if importing {
                        "data.views.keep"
                    } else {
                        "data.views.export_hint"
                    })))
                    .child(uses_codes.then(|| ui::note(tr("data.views.codes"))))
                    .child(picker.feedback()),
            ),
        )
        .child(list)
        .child(view().px_4().child(ui::caption(move || {
            nsh_core::t!(
                "data.views.selected",
                count = marked.with(HashSet::len),
                total = held.with(|v| v.choices.len())
            )
        })))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .justify_end()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(blocked)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr(action(importing)))
                        .disabled(move || blocked() || marked.with(HashSet::is_empty))
                        .on_press(submit),
                ),
        ));
    ui::modal(
        tr(title),
        px(660.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
