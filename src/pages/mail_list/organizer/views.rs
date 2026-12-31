//! Saved, account-bound follow-up views. Criteria are captured from the
//! applied controls. Loading them always runs a fresh local page query.

use fluxmail_proto::AccountId;
use nsh_core::prelude::*;

use super::{Center, Filter, Section, team};
use crate::{
    i18n::tr,
    mail_security::review_text,
    store::task_views::{CHANGED, Filters, INVALID_SEARCH, MailboxKey, Period, Preset},
    ui::{self, ButtonSize, Icon, Variant},
};

fn filter(period: Period) -> Filter {
    match period {
        Period::Active => Filter::Active,
        Period::OpenSteps => Filter::OpenSteps,
        Period::UnassignedSteps => Filter::UnassignedSteps,
        Period::Overdue => Filter::Overdue,
        Period::Today => Filter::Today,
        Period::Future => Filter::Future,
        Period::Undated => Filter::Undated,
        Period::Waiting => Filter::Waiting,
        Period::Deferred => Filter::Deferred,
        Period::Starred => Filter::Starred,
        Period::Done => Filter::Done,
    }
}

fn capture(state: Center) -> Option<Filters> {
    if state.section.get() != Section::Tasks {
        return None;
    }
    let period = match state.filter.get() {
        Filter::Active => Period::Active,
        Filter::OpenSteps => Period::OpenSteps,
        Filter::UnassignedSteps => Period::UnassignedSteps,
        Filter::Overdue => Period::Overdue,
        Filter::Today => Period::Today,
        Filter::Future => Period::Future,
        Filter::Undated => Period::Undated,
        Filter::Waiting => Period::Waiting,
        Filter::Deferred => Period::Deferred,
        Filter::Starred => Period::Starred,
        Filter::Done => Period::Done,
        _ => return None,
    };
    let values = state.team.get();
    Some(Filters {
        period,
        project: values.project,
        person: values.person,
        owner: values.owner,
        text: state.term.get(),
    })
}

fn describe(filters: &Filters) -> String {
    criteria(filters).join(" · ")
}

/// Keep fields separate for review. A project may itself contain the
/// separator and contact label used in the compact list.
fn criteria(filters: &Filters) -> Vec<String> {
    let mut parts = vec![nsh_core::t!(filter(filters.period).label())];
    let labels = team::Values {
        project: filters.project.as_deref().map(review_text),
        person: filters.person.as_deref().map(review_text),
        owner: filters.owner.as_deref().map(review_text),
    };
    parts.extend(labels.lines());
    if !filters.text.is_empty() {
        parts.push(nsh_core::t!(
            "organizer.team.views_search",
            text = review_text(&filters.text)
        ));
    }
    parts
}

fn current(state: Center) -> Option<AccountId> {
    state
        .account
        .get()
        .or_else(|| match state.store.account_ids().as_slice() {
            [only] => Some(*only),
            _ => None,
        })
}

#[derive(Clone, PartialEq)]
enum Mode {
    Browse,
    Save,
    Rename(Preset),
}

/// A saved view's row on the desktop: its name and what it filters.
const ROW_HEIGHT: f32 = 72.0;

#[derive(Clone, Copy)]
struct Editor {
    state: Center,
    owner: Owner,
    id: AccountId,
    key: Stored<MailboxKey>,
    presets: Memo<Vec<Preset>>,
    mode: Signal<Mode>,
    name: Signal<String>,
    busy: Signal<bool>,
    error: Signal<Option<&'static str>>,
}

impl Editor {
    fn available(self) -> bool {
        self.key
            .with(|key| self.state.store.task_scope(self.id).as_ref() == Some(key))
    }

    fn back(self) {
        if !self.busy.get_untracked() {
            batch(|| {
                self.mode.set(Mode::Browse);
                self.name.set(String::new());
                self.error.set(None);
            });
        }
    }

    fn open(self, preset: Preset) {
        let state = self.state;
        if !self.available() || !self.presets.with_untracked(|views| views.contains(&preset)) {
            self.error.set(Some(CHANGED));
            return;
        }
        if self.busy.get_untracked() || state.busy.get_untracked() {
            return;
        }
        if !preset.searchable() {
            self.error.set(Some(INVALID_SEARCH));
            return;
        }
        batch(|| {
            state.switch_account(Some(self.id));
            state.view_source.set(Some(self.key.get()));
            state.filter.set(filter(preset.filters.period));
            state.team.set(team::Values {
                project: preset.filters.project,
                person: preset.filters.person,
                owner: preset.filters.owner,
            });
            state.draft.set(preset.filters.text);
            state.search();
            state.views_open.set(false);
        });
    }

    fn submit(self) {
        let name = self.name.with_untracked(|input| input.trim().to_owned());
        if name.is_empty() || self.busy.get_untracked() {
            return;
        }
        match self.mode.get_untracked() {
            Mode::Browse => {}
            Mode::Save => {
                let Some(filters) = capture(self.state) else {
                    return;
                };
                let prior = self.presets.with_untracked(|views| {
                    views.iter().find(|preset| preset.named(&name)).cloned()
                });
                self.change(prior, Some(Preset { name, filters }));
            }
            Mode::Rename(prior) => {
                let filters = prior.filters.clone();
                self.change(Some(prior), Some(Preset { name, filters }));
            }
        }
    }

    fn change(self, prior: Option<Preset>, next: Option<Preset>) {
        if self.busy.get_untracked() || !self.available() {
            return;
        }
        let state = self.state;
        let saving = self.mode.get_untracked() == Mode::Save;
        if next.as_ref().is_some_and(|view| !view.searchable()) {
            self.error.set(Some(INVALID_SEARCH));
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        state.store.run_operation(async move {
            let agreed = match (&prior, &next) {
                (Some(old), Some(new)) if saving && old.filters != new.filters => {
                    ui::confirm_text(
                        nsh_core::t!(
                            "organizer.team.views_replace_title",
                            name = review_text(&old.name)
                        ),
                        nsh_core::t!(
                            "organizer.team.views_replace_detail",
                            old = criteria(&old.filters).join("\n"),
                            new = criteria(&new.filters).join("\n")
                        ),
                        "organizer.team.views_replace",
                    )
                    .await
                }
                (Some(old), None) => {
                    ui::confirm_destructive(
                        nsh_core::t!(
                            "organizer.team.views_delete_title",
                            name = review_text(&old.name)
                        ),
                        "organizer.team.views_delete_detail",
                        "organizer.team.views_delete",
                    )
                    .await
                }
                _ => Ok(true),
            };
            if !self.owner.is_live() || !state.views_open.get_untracked() {
                return;
            }
            self.busy.set(false);
            match agreed {
                Ok(false) => return,
                Err(_) => {
                    self.error.set(Some("organizer.team.views_failed"));
                    return;
                }
                Ok(true) => {}
            }
            if !self.available()
                || (saving
                    && (current(state) != Some(self.id)
                        || capture(state).as_ref() != next.as_ref().map(|view| &view.filters)))
            {
                self.error.set(Some(CHANGED));
                return;
            }
            let key = self.key.get();
            match state.store.change_task_view(&key, prior.as_ref(), next) {
                Ok(()) => {
                    if saving {
                        state.account.set(Some(self.id));
                        state.view_source.set(Some(key));
                    }
                    self.back();
                }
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
                let disabled = move || self.busy.get() || row.with(Option::is_none);
                view()
                    .style_when(|| !ui::is_compact(), |s| s.min_h(px(ROW_HEIGHT)))
                    .px_5()
                    .py_1()
                    .gap_1()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                ui::button(Variant::Outline, name)
                                    .accessibility_label(move || {
                                        Some(
                                            nsh_core::t!(
                                                "organizer.team.views_open",
                                                name = name()
                                            )
                                            .into(),
                                        )
                                    })
                                    .justify_start()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .disabled(disabled)
                                    .on_press(move || {
                                        if let Some(preset) = row.get_untracked() {
                                            self.open(preset);
                                        }
                                    }),
                            )
                            .child(
                                ui::sized_icon_button(ButtonSize::Md, Icon::Pencil, move || {
                                    nsh_core::t!("organizer.team.views_rename_item", name = name())
                                })
                                .disabled(disabled)
                                .on_press(move || {
                                    if let Some(preset) = row.get_untracked() {
                                        self.name.set(preset.name.clone());
                                        self.error.set(None);
                                        self.mode.set(Mode::Rename(preset));
                                    }
                                }),
                            )
                            .child(
                                ui::sized_icon_button(ButtonSize::Md, Icon::Trash, move || {
                                    nsh_core::t!("organizer.team.views_delete_item", name = name())
                                })
                                .disabled(disabled)
                                .on_press(move || {
                                    if let Some(preset) = row.get_untracked() {
                                        self.change(Some(preset), None);
                                    }
                                }),
                            ),
                    )
                    .child(
                        ui::caption(move || {
                            row.with(|view| {
                                view.as_ref()
                                    .map(|v| describe(&v.filters))
                                    .unwrap_or_default()
                            })
                        })
                        .truncate(),
                    )
            },
        )
        .keys(move || {
            presets.with(|views| {
                views
                    .iter()
                    .map(|view| view.name.clone())
                    .collect::<Vec<_>>()
            })
        })
        .estimated_item_size(px(ROW_HEIGHT))
        .test_id("task-views")
        .h(move || ui::rows_height(presets.with(Vec::len), ROW_HEIGHT))
        .flex_shrink(1.0)
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
    }

    fn body(self) -> impl IntoElement {
        let state = self.state;
        let editing = move || self.mode.with(|mode| *mode != Mode::Browse);
        view()
            .flex_shrink(1.0)
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(
                when(editing, move || {
                    scroll()
                        .flex_shrink(1.0)
                        .style_when(ui::is_compact, |s| s.flex_1())
                        .min_h(px(0.0))
                        .keyboard_taps(KeyboardTaps::Handled)
                        .child(
                            ui::dialog_body()
                                .gap_3()
                                .child(ui::caption(move || {
                                    self.mode.with(|mode| match mode {
                                        Mode::Rename(preset) => describe(&preset.filters),
                                        _ => capture(state)
                                            .as_ref()
                                            .map(describe)
                                            .unwrap_or_default(),
                                    })
                                }))
                                .child(when(
                                    move || self.mode.get() == Mode::Save,
                                    move || {
                                        view()
                                            .gap_1()
                                            .child(ui::note(tr("organizer.team.views_hint")))
                                            .child(when(
                                                move || {
                                                    state.draft.with(|text| {
                                                        text.trim() != state.term.get()
                                                    })
                                                },
                                                || ui::note(tr("organizer.team.views_unapplied")),
                                            ))
                                    },
                                ))
                                .child(
                                    ui::text_field("organizer.team.views_name", self.name)
                                        .disabled(move || self.busy.get())
                                        .on_edit(move || self.error.set(None))
                                        .on_submit(move || self.submit()),
                                ),
                        )
                })
                .otherwise(move || {
                    view()
                        .flex_shrink(1.0)
                        .min_h(px(0.0))
                        .style_when(ui::is_compact, |s| s.flex_1())
                        .child(when(
                            move || self.presets.with(Vec::is_empty),
                            || ui::dialog_body().child(ui::note(tr("organizer.team.views_empty"))),
                        ))
                        .child(self.rows())
                }),
            )
            .child(dynamic(move || {
                self.error
                    .get()
                    .map(|key| view().px_5().pb_2().child(ui::inline_error(tr(key))))
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .justify_end()
                    .child(when(editing, move || {
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(self.busy)
                            .on_press(move || self.back())
                    }))
                    .child(
                        when(editing, move || {
                            ui::button(Variant::Primary, move || {
                                nsh_core::t!(if self.mode.get() == Mode::Save {
                                    "organizer.team.views_save"
                                } else {
                                    "organizer.team.views_rename"
                                })
                            })
                            .disabled(move || {
                                self.busy.get() || self.name.with(|name| name.trim().is_empty())
                            })
                            .on_press(move || self.submit())
                        })
                        .otherwise(move || {
                            when(
                                move || current(state) == Some(self.id),
                                move || {
                                    ui::button(Variant::Primary, tr("organizer.team.views_current"))
                                        .disabled(self.busy)
                                        .on_press(move || {
                                            self.error.set(None);
                                            self.mode.set(Mode::Save);
                                        })
                                },
                            )
                        }),
                    ),
            ))
    }
}

pub(super) fn button(state: Center) -> impl IntoElement {
    ui::icon_button(Icon::Bookmark, "organizer.team.views")
        .disabled(state.busy)
        .on_press(move || state.views_open.set(true))
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    when(state.views_open, move || picker(state))
}

fn picker(state: Center) -> impl IntoElement {
    ui::defer_form_sync();
    let store = state.store;
    let owner = move |id| store.task_scope(id).map(|key| (id, key));
    let initial = untracked(|| current(state));
    let selected = signal(initial.and_then(owner));
    // Unrelated account events must not remount an editor that's waiting
    // for confirmation. A genuine change of mailbox invalidates the editor.
    let available = computed(move || {
        selected.with(|entry| {
            entry
                .as_ref()
                .is_none_or(|(id, key)| store.task_scope(*id).as_ref() == Some(key))
        })
    });
    effect(move || {
        if !available.get() {
            state.views_open.set(false);
            state.issue.set(Some(crate::store::Message::Label(CHANGED)));
        }
    });
    let mode = signal(Mode::Browse);
    let busy = signal(false);
    let name = signal(String::new());
    let error = signal(None);
    let close = move || {
        if busy.get_untracked() {
            return;
        }
        if mode.get_untracked() == Mode::Browse {
            state.views_open.set(false);
        } else {
            batch(|| {
                name.set(String::new());
                error.set(None);
                mode.set(Mode::Browse);
            });
        }
    };
    let account_label = move || {
        selected.with(|entry| {
            entry.as_ref().map_or_else(
                || nsh_core::t!("organizer.team.account"),
                |(id, _)| store.folder_account_address(*id),
            )
        })
    };
    let scope = if initial.is_none() {
        view()
            .gap_2()
            .items_start()
            .child(
                ui::menu(
                    ui::menu_button(ButtonSize::Md, account_label, tr("organizer.team.account")),
                    false,
                )
                .children(store.accounts().into_iter().map(move |account| {
                    let id = account.id;
                    ui::check_menu_item(
                        move || account.address.to_string(),
                        move || {
                            selected.with(|entry| entry.as_ref().is_some_and(|(now, _)| *now == id))
                        },
                        move || {
                            if !busy.get_untracked() {
                                batch(|| {
                                    selected.set(owner(id));
                                    name.set(String::new());
                                    mode.set(Mode::Browse);
                                    error.set(None);
                                });
                            }
                        },
                    )
                    .disabled(move || busy.get() || mode.get() != Mode::Browse)
                })),
            )
            .child(ui::note(tr("organizer.team.views_selected")))
            .into_element()
    } else {
        ui::caption(account_label).truncate().into_element()
    };
    let title = tr("organizer.team.views");
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 520.0))),
        )
        .child(ui::dialog_header_with_disabled_close(
            title,
            move || busy.get(),
            close,
        ))
        .child(ui::dialog_body().child(scope))
        .child(dynamic(move || {
            let Some((id, key)) = selected.get() else {
                return initial.map(|_| {
                    ui::dialog_body()
                        .child(ui::inline_error(tr(CHANGED)))
                        .into_element()
                });
            };
            Some(untracked(|| {
                let key = stored(key);
                let presets = computed(move || key.with(|k| store.task_views(k)));
                Editor {
                    state,
                    owner: Owner::current(),
                    id,
                    key,
                    presets,
                    mode,
                    name,
                    busy,
                    error,
                }
                .body()
                .into_element()
            }))
        }));
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
