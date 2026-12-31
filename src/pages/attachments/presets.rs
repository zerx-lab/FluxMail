//! Save the current controls for this mailbox, or apply one saved earlier.
//! Both the center and the compose picker use the selected source account.

use nsh_core::prelude::*;

use super::{Center, Filters, styled, tr, ui};
use crate::{
    mail_security::{has_review_codes, review_text},
    store::attachment_filters::{LIMIT, Preset, Scope},
    ui::{ButtonSize, Icon, Variant},
};

#[derive(Clone, Copy)]
struct Editor {
    center: Center,
    owner: Owner,
    open: Signal<bool>,
    scope: Stored<Option<Scope>>,
    presets: Memo<Vec<Preset>>,
    name: Signal<String>,
    error: Signal<Option<&'static str>>,
    busy: Signal<bool>,
}

impl Editor {
    fn changed(self) -> bool {
        let now = self.center.preset_scope.get();
        now.is_none() || self.scope.with(|scope| *scope != now)
    }

    fn finish_save(self) {
        self.center.preset_source.set(self.scope.get());
        self.open.set(false);
    }

    fn save_error(self) -> Option<&'static str> {
        if self.changed() {
            return Some("attachment_preset.changed");
        }
        let account = self.center.account.get();
        let controls = self.center.filters.with(|f| {
            if *f == Filters::default() {
                Some("attachment_preset.empty")
            } else {
                styled::resolve(account, f).err()
            }
        });
        controls.or_else(|| {
            self.name.with(|name| {
                let name = name.trim();
                if name.chars().count() > 60 || name.chars().any(char::is_control) {
                    Some("attachment_preset.invalid")
                } else if self.presets.with(|items| {
                    items.len() >= LIMIT && !items.iter().any(|item| item.name == name)
                }) {
                    Some("attachment_preset.limit")
                } else {
                    None
                }
            })
        })
    }

    fn submit(self) {
        let name = self.name.with_untracked(|input| input.trim().to_owned());
        if name.is_empty() || self.save_error().is_some() {
            return;
        }
        let prior = self.presets.with_untracked(|items| {
            items
                .iter()
                .find(|item| item.name == name)
                .map(|p| p.filters.clone())
        });
        let current = self.center.filters.get_untracked();
        if prior.as_ref() == Some(&current) {
            self.finish_save();
            return;
        }
        self.change(name, prior, Some(current));
    }

    fn change(self, name: String, old: Option<Filters>, new: Option<Filters>) {
        if self.busy.get_untracked() || self.changed() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let saving = new.is_some();
        let store = self.center.store;
        store.run_operation(async move {
            let agreed = if old.is_none() {
                Ok(true)
            } else if saving {
                let mut detail = nsh_core::t!("attachment_preset.replace_body");
                if let (Some(previous), Some(next)) = (&old, &new)
                    && previous.query != next.query
                    && (has_review_codes(&previous.query) || has_review_codes(&next.query))
                {
                    detail.push_str("\n\n");
                    detail.push_str(&nsh_core::t!(
                        "attachment_preset.search_change",
                        before = review_text(&previous.query),
                        after = review_text(&next.query)
                    ));
                }
                ui::confirm_text(
                    nsh_core::t!("attachment_preset.replace_title", name = review_text(&name)),
                    detail,
                    "attachment_preset.replace",
                )
                .await
            } else {
                ui::confirm_destructive_text(
                    nsh_core::t!("attachment_preset.remove_title", name = review_text(&name)),
                    nsh_core::t!("attachment_preset.remove_body"),
                    "attachment_preset.remove",
                )
                .await
            };
            if !self.owner.is_live() || !self.open.get_untracked() {
                return;
            }
            self.busy.set(false);
            match agreed {
                Ok(false) => return,
                Err(error) => {
                    store.report("notifications.attachment", error);
                    return;
                }
                Ok(true) => {}
            }
            if self.changed()
                || new
                    .as_ref()
                    .is_some_and(|f| self.center.filters.with_untracked(|now| f != now))
            {
                self.error.set(Some("attachment_preset.changed"));
                return;
            }
            // Publishing the saved list synchronously re-reads this scope.
            let result = self
                .scope
                .get()
                .ok_or("attachment_preset.changed")
                .and_then(|scope| store.change_attachment_filter(&scope, name, old.as_ref(), new));
            match result {
                Ok(()) if saving => self.finish_save(),
                Ok(()) => {}
                Err(key) => self.error.set(Some(key)),
            }
        });
    }

    fn rows(self) -> impl IntoElement {
        let presets = self.presets;
        nsh_core::element::list(
            move || presets.with(Vec::len),
            move |at| {
                let row = computed(move || presets.with(|items| items.get(at.index()).cloned()));
                let name = move || {
                    row.with(|p| p.as_ref().map(|p| review_text(&p.name)).unwrap_or_default())
                };
                let disabled =
                    move || self.changed() || self.busy.get() || row.with(Option::is_none);
                view()
                    .flex_row()
                    .items_center()
                    .px_4()
                    .py_1()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, name)
                            .accessibility_label(move || {
                                Some(nsh_core::t!("attachment_preset.apply", name = name()).into())
                            })
                            .justify_start()
                            .flex_1()
                            .min_w(px(0.0))
                            .disabled(disabled)
                            .on_press(move || {
                                if !disabled()
                                    && let Some(p) = row.get_untracked()
                                {
                                    batch(|| {
                                        self.center.filters.set(p.filters);
                                        self.center.preset_source.set(self.scope.get());
                                        self.open.set(false);
                                    });
                                }
                            }),
                    )
                    .child(
                        ui::sized_icon_button(ButtonSize::Md, Icon::Trash, move || {
                            nsh_core::t!("attachment_preset.remove_name", name = name())
                        })
                        .disabled(disabled)
                        .on_press(move || {
                            if let Some(p) = row.get_untracked() {
                                self.change(p.name, Some(p.filters), None);
                            }
                        }),
                    )
            },
        )
        .keys(move || {
            presets.with(|items| items.iter().map(|p| p.name.clone()).collect::<Vec<_>>())
        })
        .estimated_item_size(px(48.0))
        .flex_1()
        .min_h(px(0.0))
    }
}

pub(super) fn dialog(center: Center, open: Signal<bool>) -> impl IntoElement {
    ui::defer_form_sync();
    let account = center.account.get_untracked();
    let scope = stored(center.preset_scope.get_untracked());
    let presets = computed(move || {
        scope.with(|scope| {
            scope
                .as_ref()
                .map(|s| center.store.attachment_filters(s))
                .unwrap_or_default()
        })
    });
    let editor = Editor {
        center,
        owner: Owner::current(),
        open,
        scope,
        presets,
        name: signal(String::new()),
        error: signal(None),
        busy: signal(false),
    };
    effect(move || {
        if editor.changed() {
            open.set(false);
        }
    });
    let close = move || open.set(false);
    let title = tr("attachment_preset.title");
    let save_error = computed(move || editor.save_error());
    let disabled = move || {
        editor.busy.get()
            || save_error.get().is_some()
            || editor.name.with(|name| name.trim().is_empty())
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 520.0))),
        )
        .child(ui::dialog_title(title, close))
        .child(
            scroll()
                .max_h(percentage(55.0))
                .min_h(px(0.0))
                .flex_shrink(1.0)
                .keyboard_taps(KeyboardTaps::Handled)
                .child(
                    ui::dialog_body()
                        .gap_2()
                        .child(
                            ui::caption(move || {
                                nsh_core::t!(
                                    "attachment_preset.scope",
                                    account = account.map_or_else(
                                        || nsh_core::t!("mail.all_accounts"),
                                        |id| center.store.folder_account_address(id)
                                    )
                                )
                            })
                            .truncate(),
                        )
                        .child(ui::note(tr("attachment_preset.hint")))
                        .child(
                            ui::text_field("attachment_preset.name", editor.name)
                                .disabled(move || editor.busy.get())
                                .on_edit(move || editor.error.set(None))
                                .on_submit(move || editor.submit()),
                        )
                        .child(dynamic(move || {
                            editor.error.get().or_else(|| save_error.get()).map(|key| {
                                if key == "attachment_preset.empty" {
                                    ui::note(tr(key)).into_element()
                                } else {
                                    ui::inline_error(tr(key)).into_element()
                                }
                            })
                        })),
                ),
        )
        .child(when(
            move || !presets.with(Vec::is_empty),
            move || {
                ui::group_heading(tr("attachment_preset.list"))
                    .px_4()
                    .pb_1()
            },
        ))
        .child(editor.rows())
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.close")).on_press(close))
                .child(
                    ui::button(Variant::Primary, tr("attachment_preset.save"))
                        .test_id("attachment-preset-save")
                        .disabled(disabled)
                        .on_press(move || editor.submit()),
                ),
        ));
    ui::modal(
        title,
        px(480.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
