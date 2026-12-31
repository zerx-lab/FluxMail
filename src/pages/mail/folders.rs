//! Folder-management panel, shown by the workbench beside its account rail
//! and by the mail sidebar elsewhere.

mod colors;
mod quota;

pub(super) use colors::indicator as color_indicator;

use fluxmail_proto::{AccountId, Mailbox, MailboxId, MailboxRole, MessageScope};
use nsh_core::prelude::*;

use super::folder_glyph;
use crate::{
    i18n::tr,
    nav::{folder_display_name, folder_sort_rank},
    pages::settings::folder_transfer,
    store::{
        Message, Store,
        folders::{FolderSupport, archive_candidate},
        use_preferences,
    },
    ui::{self, Icon, ModalPlacement, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameEdit {
    Create(Option<MailboxId>),
    Rename(MailboxId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Name(NameEdit),
    Color(MailboxId),
    Quota,
    Transfer(MailboxId),
}

#[derive(Clone, Copy)]
struct Panel {
    store: Store,
    account: AccountId,
    mode: Signal<Mode>,
    selected: Signal<Option<MailboxId>>,
    busy: Signal<bool>,
}

pub(super) fn management(store: Store, open: Signal<Option<AccountId>>) -> impl IntoElement {
    dynamic(move || {
        let account = open.get()?;
        Some(untracked(|| {
            let panel = Panel {
                store,
                account,
                mode: signal(Mode::Browse),
                selected: signal(None),
                busy: signal(false),
            };
            let close = move || open.set(None);
            effect(move || {
                if store.folder_support(account).is_none() {
                    close();
                }
            });
            panel.view(close).into_element()
        }))
    })
}

impl Panel {
    fn view(self, close: impl Fn() + Copy + 'static) -> impl IntoElement {
        let compact = ui::is_compact();
        let placement = if compact {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        };
        let title = move || match self.mode.get() {
            Mode::Browse => nsh_core::t!("mailbox.manage.title"),
            Mode::Name(edit) => nsh_core::t!(edit.title()),
            Mode::Color(_) => nsh_core::t!("mailbox.manage.color_title"),
            Mode::Quota => nsh_core::t!("mailbox.manage.quota_title"),
            Mode::Transfer(_) => nsh_core::t!("data.mail.title"),
        };
        let content = view()
            .when(compact, |body| body.flex_1())
            .when(!compact, |body| {
                body.h(move || px((window().height.0 - 48.0).clamp(0.0, 560.0)))
            })
            .min_h(px(0.0))
            .child(ui::dialog_title_when(
                title,
                move || matches!(self.mode.get(), Mode::Name(_)),
                close,
            ))
            .child(self.browse().style_when(
                move || self.mode.get() != Mode::Browse,
                |style| style.hidden(),
            ))
            .child(dynamic(move || {
                let mode = self.mode.get();
                untracked(|| match mode {
                    Mode::Browse => None,
                    Mode::Name(edit) => Some(self.name_editor(edit).into_element()),
                    Mode::Color(id) => Some(colors::editor(self, id).into_element()),
                    Mode::Quota => Some(quota::view(self).into_element()),
                    Mode::Transfer(id) => Some(self.transfer(id).into_element()),
                })
            }));
        let back = move || match self.mode.get_untracked() {
            Mode::Browse => close(),
            _ if !self.busy.get_untracked() => self.mode.set(Mode::Browse),
            _ => {}
        };
        ui::modal(title, ui::DIALOG_WIDTH, placement, back, content)
    }

    fn browse(self) -> View {
        let create = element_ref();
        let quota = element_ref();
        let actions = element_ref();
        if is_desktop() {
            let previous = stored(Mode::Browse);
            effect(move || {
                let mode = self.mode.get();
                let from = previous.replace(mode);
                if mode == Mode::Browse {
                    match from {
                        Mode::Browse => {}
                        Mode::Name(NameEdit::Create(None)) => create.focus(),
                        Mode::Quota => quota.focus(),
                        Mode::Color(_) | Mode::Name(_) | Mode::Transfer(_) => actions.focus(),
                    }
                }
            });
        }
        let support = computed(move || self.store.folder_support(self.account).unwrap_or_default());
        let folders = computed(move || {
            let mut folders = self.store.account_folders(self.account);
            folders.sort_unstable_by(|a, b| {
                folder_sort_rank(a)
                    .cmp(&folder_sort_rank(b))
                    .then_with(|| a.path.cmp(&b.path))
                    .then_with(|| a.id.cmp(&b.id))
            });
            folders
        });
        let selected = computed(move || {
            self.selected.get().and_then(|id| {
                folders.with(|folders| folders.iter().any(|folder| folder.id == id).then_some(id))
            })
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                ui::dialog_body()
                    .gap_2()
                    .child(ui::note(move || {
                        self.store.folder_account_address(self.account)
                    }))
                    .child(when(
                        move || !support.with(|support| support.configured),
                        || ui::note(tr("mailbox.manage.unconfigured")),
                    )),
            )
            .child(
                nsh_core::element::list(
                    move || folders.with(Vec::len),
                    move |at| {
                        let folder = computed(move || {
                            folders.with(|folders| folders.get(at.index()).cloned())
                        });
                        self.row(folder, support)
                    },
                )
                .keys(move || {
                    folders.with(|folders| {
                        folders
                            .iter()
                            .map(|folder| folder.id.get())
                            .collect::<Vec<_>>()
                    })
                })
                .estimated_item_size(px(if is_desktop() { 28.0 } else { 48.0 }))
                .test_id("folder-management-list")
                .px_4()
                .min_h(px(0.0))
                .flex_1()
                .empty(ui::empty_state(
                    "mailbox.manage.empty",
                    "mailbox.manage.empty_help",
                )),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::icon_label_button(
                            Variant::Primary,
                            Icon::Plus,
                            tr("mailbox.manage.new_menu"),
                        )
                        .element_ref(&create)
                        .disabled(move || {
                            self.busy.get() || !support.with(|support| support.configured)
                        })
                        .on_press(move || self.mode.set(Mode::Name(NameEdit::Create(None)))),
                    )
                    .child(when(
                        move || support.with(|support| support.quota),
                        move || {
                            ui::button(Variant::Ghost, tr("mailbox.manage.quota_menu"))
                                .element_ref(&quota)
                                .disabled(self.busy)
                                .on_press(move || self.mode.set(Mode::Quota))
                        },
                    ))
                    .child(when(
                        move || selected.with(Option::is_some),
                        move || {
                            let trash = computed(move || {
                                selected
                                    .get()
                                    .and_then(|id| self.store.managed_folder(id))
                                    .is_some_and(|folder| folder.role == MailboxRole::Trash)
                            });
                            dynamic(move || {
                                self.actions_menu(selected, support.get(), trash.get(), actions)
                            })
                        },
                    )),
            ))
    }

    fn row(self, folder: Memo<Option<Mailbox>>, support: Memo<FolderSupport>) -> impl IntoElement {
        let label = move || {
            folder.with(|folder| {
                folder
                    .as_ref()
                    .map_or_else(String::new, folder_display_name)
            })
        };
        let unread = move || folder.with(|folder| folder.as_ref().map_or(0, |entry| entry.unread));
        let subscribed =
            move || folder.with(|folder| folder.as_ref().is_none_or(|entry| entry.subscribed));
        let is_selected = move || {
            self.selected.get().is_some_and(|id| {
                folder.with(|folder| folder.as_ref().is_some_and(|entry| entry.id == id))
            })
        };
        let name = move || nsh_core::t!("mailbox.manage.row", folder = label());
        let glyph = computed(move || {
            folder.with(|folder| {
                folder
                    .as_ref()
                    .map_or(Icon::Folder, |entry| folder_glyph(entry.role))
            })
        });
        let leading = dynamic(move || {
            ui::theme::folder_glyph(glyph.get(), move || {
                folder.with(|folder| {
                    folder
                        .as_ref()
                        .and_then(|entry| colors::indicator(entry.color.as_ref()))
                })
            })
        });
        ui::sidebar_row_with_leading(leading, label, is_selected)
            .accessibility_label(move || Some(SharedString::from(name())))
            .accessibility_value(move || {
                if support.with(|support| support.subscriptions) && !subscribed() {
                    Some(nsh_core::AccessibilityValue {
                        text: Some(std::sync::Arc::from(nsh_core::t!(
                            "mailbox.manage.unsubscribed"
                        ))),
                        ..nsh_core::AccessibilityValue::default()
                    })
                } else {
                    ui::unread_value(unread())
                }
            })
            .child(when(
                move || support.with(|support| support.subscriptions) && !subscribed(),
                || {
                    view()
                        .accessibility_elements_hidden(true)
                        .child(ui::list_status(tr("mailbox.manage.unsubscribed"), || false))
                },
            ))
            .child(ui::count_badge(std::rc::Rc::new(unread)))
            .on_press(move || {
                self.selected
                    .set(folder.with_untracked(|folder| folder.as_ref().map(|entry| entry.id)))
            })
    }

    fn actions_menu(
        self,
        selected: Memo<Option<MailboxId>>,
        support: FolderSupport,
        trash: bool,
        trigger: ElementRef,
    ) -> impl IntoElement {
        let id = move || selected.get_untracked();
        let folder = computed(move || selected.get().and_then(|id| self.store.managed_folder(id)));
        let prefs = use_preferences();
        let is_archive = move || {
            selected
                .get()
                .is_some_and(|id| prefs.archive_folder(self.account) == Some(id))
        };
        let actions = computed(move || {
            selected
                .get()
                .map_or_else(Default::default, |id| self.store.folder_actions(id))
        });
        let disabled = move || self.busy.get() || !support.configured;
        let subscribed =
            move || folder.with(|folder| folder.as_ref().is_none_or(|entry| entry.subscribed));
        let can_mark = move || actions.with(|actions| actions.mark_read);
        let can_empty = move || actions.with(|actions| actions.empty);
        let can_delete = move || actions.with(|actions| actions.delete);
        ui::trailing_menu(
            ui::menu_button(
                ui::ButtonSize::Md,
                tr("mailbox.manage.actions"),
                tr("mailbox.manage.actions"),
            )
            .element_ref(&trigger),
        )
        .child(
            ui::menu_item(
                Some(Icon::Plus),
                tr("mailbox.manage.child_menu"),
                move || {
                    if let Some(id) = id() {
                        self.mode.set(Mode::Name(NameEdit::Create(Some(id))));
                    }
                },
            )
            .disabled(move || disabled() || !actions.with(|actions| actions.create_child)),
        )
        .child(
            ui::menu_item(None, tr("mailbox.manage.rename_menu"), move || {
                if let Some(id) = id() {
                    self.mode.set(Mode::Name(NameEdit::Rename(id)));
                }
            })
            .disabled(move || disabled() || !actions.with(|actions| actions.rename)),
        )
        .child(
            ui::menu_item(Some(Icon::MailCheck), tr("mail.mark_all_read"), move || {
                if let Some(id) = id() {
                    self.operate(self.store.mark_all_read(MessageScope::Mailbox(id)));
                }
            })
            .disabled(move || {
                disabled()
                    || !can_mark()
                    || folder.with(|folder| folder.as_ref().is_none_or(|entry| entry.unread == 0))
            }),
        )
        .child(when(
            move || {
                support.configured
                    && (is_archive() || folder.with(|f| f.as_ref().is_some_and(archive_candidate)))
            },
            move || {
                ui::menu_item(
                    Some(Icon::Archive),
                    move || {
                        nsh_core::t!(if is_archive() {
                            "mail.archive.reset"
                        } else {
                            "mail.archive.use"
                        })
                    },
                    move || {
                        if let Some(id) = id() {
                            prefs.set_archive_folder(self.account, (!is_archive()).then_some(id));
                        }
                    },
                )
                .disabled(disabled)
            },
        ))
        .when(support.subscriptions, |menu| {
            menu.child(
                ui::menu_item(
                    None,
                    move || {
                        let key = if subscribed() {
                            "mailbox.manage.unsubscribe"
                        } else {
                            "mailbox.manage.subscribe"
                        };
                        nsh_core::t!(key)
                    },
                    move || {
                        if let Some(id) = id() {
                            self.operate(self.store.subscribe_folder(id, !untracked(subscribed)));
                        }
                    },
                )
                .disabled(move || disabled() || !actions.with(|actions| actions.subscribe)),
            )
        })
        .when(support.colors, |menu| {
            menu.child(
                ui::menu_item(
                    Some(Icon::Palette),
                    tr("mailbox.manage.color_menu"),
                    move || {
                        if let Some(id) = id() {
                            self.mode.set(Mode::Color(id));
                        }
                    },
                )
                .disabled(move || disabled() || !actions.with(|actions| actions.color)),
            )
        })
        .child(super::super::offline::folder_item(
            move || selected.get(),
            move || self.busy.get(),
        ))
        .child(
            ui::menu_item(Some(Icon::FileArchive), tr("data.mail.menu"), move || {
                if let Some(id) = id() {
                    self.mode.set(Mode::Transfer(id));
                }
            })
            .disabled(move || {
                self.busy.get()
                    || folder.with(|folder| folder.as_ref().is_none_or(|entry| !entry.selectable))
            }),
        )
        .child(ui::menu_separator())
        .child(if trash {
            ui::danger_menu_item(
                Some(Icon::Trash),
                tr("mailbox.manage.empty_trash_menu"),
                move || {
                    if let Some(id) = id() {
                        self.confirm(id, true, false);
                    }
                },
            )
            .disabled(move || {
                disabled()
                    || !can_empty()
                    || folder.with(|folder| folder.as_ref().is_none_or(|entry| entry.total == 0))
            })
        } else {
            ui::danger_menu_item(
                Some(Icon::Trash),
                tr("mailbox.manage.delete_menu"),
                move || {
                    if let Some(id) = id() {
                        self.confirm(id, false, support.labels);
                    }
                },
            )
            .disabled(move || disabled() || !can_delete())
        })
    }

    fn transfer(self, id: MailboxId) -> impl IntoElement {
        let back = element_ref();
        let focus_back = stored(is_desktop());
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll().flex_1().min_h(px(0.0)).child(
                    ui::dialog_body()
                        .gap_4()
                        .child(ui::note(move || self.folder_name(id)))
                        .child(folder_transfer(self.store, id)),
                ),
            )
            .child(ui::dialog_footer(
                ui::button(Variant::Ghost, tr("mailbox.manage.back"))
                    .element_ref(&back)
                    .on_layout(move |_: &Bounds<Points>| {
                        if focus_back.replace(false) {
                            back.focus();
                        }
                    })
                    .on_press(move || self.mode.set(Mode::Browse)),
            ))
    }

    fn operate(self, action: impl Future<Output = Result<(), Message>> + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.store.run_operation(async move {
            let result = action.await;
            self.busy.try_set(false);
            if let Err(error) = result {
                self.store.report("mailbox.manage.failure", error);
            }
        });
    }

    fn confirm(self, id: MailboxId, empty: bool, labels: bool) {
        let Some(folder) = self.store.managed_folder(id) else {
            return;
        };
        let folder = folder_display_name(&folder);
        let (title, consequence, action) = if empty {
            (
                nsh_core::t!("mailbox.manage.empty_trash_question", folder = &folder),
                "mailbox.manage.empty_trash_consequence",
                "mailbox.manage.empty_trash",
            )
        } else {
            let consequence = if labels {
                "mailbox.manage.delete_label_consequence"
            } else {
                "mailbox.manage.delete_consequence"
            };
            (
                nsh_core::t!("mailbox.manage.delete_question", folder = &folder),
                consequence,
                "mailbox.manage.delete",
            )
        };
        self.operate(async move {
            if ui::confirm_destructive(title, consequence, action).await? {
                if empty {
                    self.store.empty_trash(id).await?;
                } else {
                    self.store.delete_folder(id).await?;
                }
            }
            Ok(())
        });
    }

    fn name_editor(self, edit: NameEdit) -> impl IntoElement {
        let draft = signal(match edit {
            NameEdit::Rename(id) => self
                .store
                .managed_folder(id)
                .map_or_else(String::new, |folder| folder.name().to_owned()),
            NameEdit::Create(_) => String::new(),
        });
        let issue = signal(None::<Message>);
        let submit = move || {
            let name = draft.with_untracked(|draft| draft.trim().to_owned());
            if !name.is_empty() {
                self.save(issue, async move {
                    match edit {
                        NameEdit::Create(parent) => {
                            self.store.create_folder(self.account, parent, name).await
                        }
                        NameEdit::Rename(id) => self.store.rename_folder(id, name).await,
                    }
                });
            }
        };
        let target = match edit {
            NameEdit::Rename(id) => Some(id),
            NameEdit::Create(parent) => parent,
        };
        let body = ui::dialog_body()
            .gap_3()
            .child(target.map(|id| ui::note(move || self.folder_name(id))))
            .child(
                ui::text_field("mailbox.manage.name", draft)
                    .auto_focus()
                    .disabled(move || self.busy.get())
                    .on_edit(move || issue.set(None))
                    .on_submit(submit),
            );
        self.editor(
            body,
            issue,
            edit.submit(),
            move || draft.with(|draft| draft.trim().is_empty()),
            submit,
        )
    }

    fn folder_name(self, id: MailboxId) -> String {
        self.store
            .managed_folder(id)
            .as_ref()
            .map_or_else(String::new, folder_display_name)
    }

    fn editor(
        self,
        body: impl IntoElement,
        issue: Signal<Option<Message>>,
        action: &'static str,
        invalid: impl Fn() -> bool + 'static,
        submit: impl Fn() + 'static,
    ) -> impl IntoElement {
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(body),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .gap_2()
                    .child(when(
                        move || issue.with(Option::is_some),
                        move || {
                            ui::inline_error(move || {
                                issue.with(|issue| {
                                    issue.as_ref().map_or_else(String::new, Message::text)
                                })
                            })
                        },
                    ))
                    .child(
                        view()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(
                                ui::button(Variant::Outline, tr("common.cancel"))
                                    .disabled(self.busy)
                                    .on_press(move || self.mode.set(Mode::Browse)),
                            )
                            .child(
                                ui::button(Variant::Primary, tr(action))
                                    .disabled(move || self.busy.get() || invalid())
                                    .busy(self.busy)
                                    .on_press(submit),
                            ),
                    ),
            ))
    }

    fn save(
        self,
        issue: Signal<Option<Message>>,
        action: impl Future<Output = Result<(), Message>> + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.busy.set(true);
            issue.set(None);
        });
        self.store.run_operation(async move {
            let result = action.await;
            batch(|| {
                self.busy.try_set(false);
                match result {
                    Ok(()) => {
                        self.mode.try_set(Mode::Browse);
                    }
                    Err(error) => {
                        if issue.try_get().is_some() {
                            issue.set(Some(error));
                        } else {
                            self.store.report("mailbox.manage.failure", error);
                        }
                    }
                }
            });
        });
    }
}

impl NameEdit {
    fn title(self) -> &'static str {
        match self {
            Self::Create(None) => "mailbox.manage.new_title",
            Self::Create(Some(_)) => "mailbox.manage.child_title",
            Self::Rename(_) => "mailbox.manage.rename_title",
        }
    }

    fn submit(self) -> &'static str {
        match self {
            Self::Create(_) => "mailbox.manage.create",
            Self::Rename(_) => "mailbox.manage.rename",
        }
    }
}
