//! Small named combinations of the same actions the mail menus offer.
//! No rule runs on its own. A new shortcut starts with no steps enabled.

use super::message_actions::Targets;
use crate::{
    i18n::tr,
    store::{Preferences, Store, Workflow, WorkflowEnd, use_preferences, use_store},
    ui::{self, Icon, Variant},
};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Editor(Signal<Option<Workflow>>);

impl Editor {
    fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let state = Self(signal(None));
            provide_context(state);
            state
        })
    }
}

pub(crate) fn provide_workflows() {
    Editor::ensure();
}

fn presets() -> [Workflow; 3] {
    [
        Workflow {
            name: nsh_core::t!("workflow.important"),
            star: true,
            pin: true,
            ..Workflow::default()
        },
        Workflow {
            name: nsh_core::t!("workflow.tomorrow"),
            read: true,
            end: WorkflowEnd::Tomorrow,
            ..Workflow::default()
        },
        Workflow {
            name: nsh_core::t!("workflow.archive"),
            read: true,
            end: WorkflowEnd::Archive,
            ..Workflow::default()
        },
    ]
}

pub(super) fn menu(store: Store, targets: Targets) -> impl IntoElement {
    let editor = Editor::ensure();
    let prefs = use_preferences();
    ui::submenu(Some(Icon::Layers), tr("workflow.title"), move || {
        let run = |flow: Workflow| {
            let name = flow.name.clone();
            let targets = Rc::clone(&targets);
            ui::menu_item(
                None,
                move || name.clone(),
                move || store.run_workflow(prefs, flow.clone(), targets()),
            )
            .disabled(move || store.workflow_busy())
            .into_element()
        };
        let mut items: Vec<_> = presets().into_iter().map(run).collect();
        let custom = prefs.workflows();
        if !custom.is_empty() {
            items.push(ui::menu_separator().into_element());
            items.extend(custom.into_iter().map(run));
            items.push(
                ui::submenu(Some(Icon::Pencil), tr("workflow.manage"), move || {
                    prefs
                        .workflows()
                        .into_iter()
                        .map(|flow| {
                            let name = flow.name.clone();
                            ui::menu_item(
                                None,
                                move || name.clone(),
                                move || editor.0.set(Some(flow.clone())),
                            )
                            .into_element()
                        })
                        .collect()
                })
                .into_element(),
            );
        }
        items.push(ui::menu_separator().into_element());
        items.push(
            ui::menu_item(Some(Icon::Plus), tr("workflow.new"), move || {
                editor.0.set(Some(Workflow::default()))
            })
            .into_element(),
        );
        items
    })
}

pub(crate) fn workflow_dialog() -> impl IntoElement {
    let editor = Editor::ensure();
    let store = use_store();
    let prefs = use_preferences();
    dynamic(move || {
        let original = editor.0.get()?;
        Some(untracked(|| {
            form(editor, store, prefs, original).into_element()
        }))
    })
}

fn finish_label(end: WorkflowEnd) -> &'static str {
    match end {
        WorkflowEnd::Stay => "workflow.stay",
        WorkflowEnd::Aside => "workflow.aside",
        WorkflowEnd::Tomorrow => "workflow.defer",
        WorkflowEnd::NextWeek => "workflow.week",
        WorkflowEnd::Archive => "mail.reader.archive",
        WorkflowEnd::Folder => "workflow.folder.move",
    }
}

fn form(editor: Editor, store: Store, prefs: Preferences, original: Workflow) -> impl IntoElement {
    ui::defer_form_sync();
    let editing = !original.name.is_empty();
    let title = if editing {
        "workflow.edit"
    } else {
        "workflow.new"
    };
    let name = signal(original.name.clone());
    let read = signal(original.read);
    let star = signal(original.star);
    let pin = signal(original.pin);
    let tag = signal(original.tag);
    let end = signal(original.end);
    let folder = signal(original.folder.clone());
    let choosing = signal(false);
    let error = signal(None::<&'static str>);
    let busy = signal(false);
    let close = move || {
        if choosing.get_untracked() {
            choosing.set(false);
        } else if !busy.get_untracked() {
            editor.0.try_set(None);
        }
    };
    let base = original.clone();
    let save = move || {
        let flow = Workflow {
            name: name.get_untracked().trim().to_owned(),
            read: read.get_untracked(),
            star: star.get_untracked(),
            pin: pin.get_untracked(),
            tag: tag.get_untracked(),
            end: end.get_untracked(),
            folder: if end.get_untracked() == WorkflowEnd::Folder {
                folder.get_untracked()
            } else {
                None
            },
        };
        let mut all = prefs.workflows();
        let invalid =
            if flow.name.is_empty()
                || flow.name.chars().count() > 60
                || flow.name.chars().any(char::is_control)
            {
                Some("workflow.invalid_name")
            } else if !flow.has_steps() {
                Some("workflow.no_steps")
            } else if flow.tag.is_some_and(|id| store.tag(id).is_none()) {
                Some("workflow.missing_tag")
            } else if flow.end == WorkflowEnd::Folder && flow.folder.is_none() {
                Some("workflow.folder.required")
            } else if flow.end == WorkflowEnd::Folder && flow.destination(store).is_none() {
                Some("workflow.folder.missing")
            } else if all.iter().chain(presets().iter()).any(|other| {
                *other != base && other.name.to_lowercase() == flow.name.to_lowercase()
            }) {
                Some("workflow.taken")
            } else {
                None
            };
        if let Some(key) = invalid {
            error.set(Some(key));
            return;
        }
        if editing {
            let Some(existing) = all.iter_mut().find(|flow| **flow == base) else {
                error.set(Some("organizer.conflict"));
                return;
            };
            *existing = flow;
        } else {
            all.push(flow);
        }
        prefs.set_workflows(all);
        close();
    };
    let remove = move || {
        let deleting = original.clone();
        busy.set(true);
        store.run_operation(async move {
            let answer = ui::confirm_destructive(
                nsh_core::t!("workflow.remove_title", name = deleting.name.clone()),
                "workflow.remove_detail",
                "workflow.remove",
            )
            .await;
            busy.try_set(false);
            match answer {
                Ok(true) => {
                    let mut all = prefs.workflows();
                    all.retain(|flow| *flow != deleting);
                    prefs.set_workflows(all);
                    close();
                }
                Ok(false) => {}
                Err(reason) => store.report("workflow.title", reason),
            }
        });
    };
    let tag_menu = ui::menu(
        ui::dropdown_field_trigger(
            move || {
                SharedString::from(tag.get().map_or_else(
                    || nsh_core::t!("workflow.no_tag"),
                    |id| {
                        store
                            .tag(id)
                            .map_or_else(|| nsh_core::t!("mail.smart.missing_tag"), |tag| tag.name)
                    },
                ))
            },
            tr("mail.smart.tag"),
            move || !busy.get(),
        ),
        false,
    )
    .child(ui::check_menu_item(
        tr("workflow.no_tag"),
        move || tag.get().is_none(),
        move || tag.set(None),
    ))
    .children(store.tags().into_iter().map(|item| {
        let id = item.id;
        ui::check_menu_item(
            move || item.name.clone(),
            move || tag.get() == Some(id),
            move || tag.set(Some(id)),
        )
    }));
    let destination = ui::menu(
        ui::dropdown_field_trigger(
            move || SharedString::from(nsh_core::t!(finish_label(end.get()))),
            tr("workflow.end"),
            move || !busy.get(),
        ),
        false,
    )
    .children(
        [
            WorkflowEnd::Stay,
            WorkflowEnd::Aside,
            WorkflowEnd::Tomorrow,
            WorkflowEnd::NextWeek,
            WorkflowEnd::Archive,
            WorkflowEnd::Folder,
        ]
        .map(|option| {
            ui::check_menu_item(
                tr(finish_label(option)),
                move || end.get() == option,
                move || {
                    end.set(option);
                    error.set(None);
                },
            )
        }),
    );
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .child(ui::dialog_header_with_disabled_close(
            tr(title),
            move || busy.get(),
            close,
        ))
        .child(
            scroll()
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(480.0)))
                .child(
                    ui::dialog_body()
                        .gap_2()
                        .child(
                            ui::text_field("workflow.name", name)
                                .auto_focus()
                                .disabled(move || busy.get())
                                .on_edit(move || error.set(None)),
                        )
                        .child(ui::caption(tr("workflow.hint")))
                        .children(
                            [
                                ("mail.reader.mark_read", read),
                                ("mail.reader.star", star),
                                ("triage.pin", pin),
                            ]
                            .map(|(label, value)| {
                                ui::switch_row(
                                    label,
                                    None,
                                    move || value.get(),
                                    move |on| value.set(on),
                                )
                                .disabled(busy)
                            }),
                        )
                        .child(ui::caption(tr("mail.smart.tag")))
                        .child(tag_menu)
                        .child(ui::caption(tr("workflow.end")))
                        .child(destination)
                        .child(when(
                            move || end.get() == WorkflowEnd::Folder,
                            move || {
                                view()
                                    .gap_2()
                                    .child(ui::note(tr("workflow.folder.hint")))
                                    .child(dynamic(move || {
                                        let chosen = folder.get()?;
                                        Some(match chosen.current(store) {
                                            Some(mailbox) => ui::caption(move || {
                                                nsh_core::t!(
                                                    "workflow.folder.chosen",
                                                    name =
                                                        crate::nav::folder_display_name(&mailbox),
                                                    account = chosen.address.clone()
                                                )
                                            })
                                            .into_element(),
                                            None => ui::inline_error(tr("workflow.folder.missing"))
                                                .into_element(),
                                        })
                                    }))
                                    .child(
                                        ui::button(Variant::Outline, tr("workflow.folder.choose"))
                                            .disabled(busy)
                                            .on_press(move || choosing.set(true)),
                                    )
                            },
                        )),
                ),
        )
        .child(dynamic(move || {
            error.get().map(|key| {
                view()
                    .px_5()
                    .py_1()
                    .child(ui::inline_error(tr(key)))
                    .into_element()
            })
        }))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(editing.then(|| {
                    ui::button(Variant::Ghost, tr("workflow.remove"))
                        .disabled(busy)
                        .on_press(remove)
                }))
                .child(view().flex_1())
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr("workflow.save"))
                        .disabled(busy)
                        .on_press(save),
                ),
        ))
        .child(when(choosing, move || {
            ui::palette(
                tr("workflow.folder.choose"),
                tr("mail.reader.find_folder"),
                tr("mail.reader.no_folders"),
                move || {
                    let selected = folder.get();
                    store
                        .workflow_folders()
                        .into_iter()
                        .map(|(target, label)| ui::PaletteItem {
                            id: target.id.get().to_string(),
                            label,
                            checked: selected.as_ref() == Some(&target),
                            group: target.address,
                            shortcut: None,
                        })
                        .collect()
                },
                move |id| {
                    let target = store
                        .workflow_folders()
                        .into_iter()
                        .find(|(target, _)| target.id.get().to_string() == id)
                        .map(|(target, _)| target);
                    error.set(target.is_none().then_some("workflow.folder.missing"));
                    folder.set(target);
                    choosing.set(false);
                },
                move || choosing.set(false),
            )
        }));
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
