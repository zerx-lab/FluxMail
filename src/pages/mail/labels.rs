//! Tags and smart folders: their sidebar sections, editors and menus.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, KeywordHue, MessageId, SavedSearch, SavedSearchId, Search, SearchCriteria,
    SearchScope, Tag, TagId,
};
use nsh_base::ButtonElement;
use nsh_core::prelude::*;

use super::section;
use crate::{
    i18n::tr,
    nav::{Mailbox, Nav},
    store::{Message, SidebarGroup, Store, use_store},
    ui::{self, Icon, Variant, menu_item},
};

/// The tag editor's open request.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TagRequest {
    /// A new tag, put on these messages once it exists.
    Create(Vec<MessageId>),
    Rename(TagId),
    Recolor(TagId),
}

/// The smart folder editor's open request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmartRequest {
    Create,
    Edit(SavedSearchId),
}

/// What the account field of the smart folder editor stands for: a scope the
/// editor cannot show is kept as it was until the person picks another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountScope {
    Keep,
    All,
    Account(AccountId),
}

/// The shared dialog state, provided by the app's root so menus anywhere in
/// the window (a reader's own tab too) can open an editor.
#[derive(Clone, Copy)]
pub(crate) struct LabelDialogs {
    tag: Signal<Option<TagRequest>>,
    smart: Signal<Option<SmartRequest>>,
}

impl LabelDialogs {
    pub(crate) fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let state = Self {
                tag: signal(None),
                smart: signal(None),
            };
            provide_context(state);
            state
        })
    }

    fn open_tag(self, request: TagRequest) {
        self.tag.set(Some(request));
    }

    /// Opens the editor of a new tag, which `messages` get once it exists.
    pub(crate) fn open_new_tag(self, messages: Vec<MessageId>) {
        self.open_tag(TagRequest::Create(messages));
    }

    pub(crate) fn open_smart(self, request: SmartRequest) {
        self.smart.set(Some(request));
    }
}

/// Shares the editors' state with the whole window; [`label_dialogs`] shows
/// them.
pub(crate) fn provide_label_dialogs() {
    LabelDialogs::ensure();
}

/// The tag and smart folder editors, over whatever the window shows.
pub(crate) fn label_dialogs() -> impl IntoElement {
    let store = use_store();
    let state = LabelDialogs::ensure();
    view()
        .child(dynamic(move || {
            let request = state.tag.get()?;
            Some(untracked(|| {
                tag_dialog(store, state, request).into_element()
            }))
        }))
        .child(dynamic(move || {
            let request = state.smart.get()?;
            Some(untracked(|| {
                smart_dialog(store, state, request).into_element()
            }))
        }))
}

/// A row the person made, with what can be done with it at its end.
fn managed_row<A: IntoIterator<Item = AnyElement>>(
    row: ButtonElement,
    name: impl Fn() -> String + 'static,
    actions: impl Fn() -> A,
) -> AnyElement {
    ui::sidebar_row_with_menu(
        row.child(ui::row_menu_space()),
        move || nsh_core::t!("sidebar.row_menu", name = name()),
        actions,
    )
}

/// The tags section of both the unified and the account sidebar.
pub(super) fn tags_section(store: Store, nav: Nav) -> impl IntoElement {
    let dialogs = LabelDialogs::ensure();
    let tags = move || {
        each(
            move || store.tags(),
            |tag: &Tag| tag.id,
            move |tag, _| {
                let id = tag.with_untracked(|tag| tag.id);
                let selected = move || nav.unified_mailbox() == Some(Mailbox::Tag(id));
                let current = computed(move || tag.get());
                let row = ui::sidebar_row_with_leading(
                    ui::tag_glyph(move || ui::hue_color(tag.with(|tag| tag.color))),
                    move || tag.with(|tag| tag.name.clone()),
                    selected,
                )
                .on_press(move || nav.select_mailbox(Mailbox::Tag(id)));
                let actions = move || {
                    [
                        menu_item(Some(Icon::Pencil), tr("mail.tag.rename_menu"), move || {
                            dialogs.open_tag(TagRequest::Rename(id))
                        })
                        .into_element(),
                        menu_item(
                            Some(Icon::Palette),
                            tr("mail.tag.recolor_menu"),
                            move || dialogs.open_tag(TagRequest::Recolor(id)),
                        )
                        .into_element(),
                        ui::menu_separator().into_element(),
                        ui::danger_menu_item(
                            Some(Icon::Trash),
                            tr("mail.tag.delete_menu"),
                            move || {
                                let tag = current.get();
                                store.run_operation(delete_tag(store, tag));
                            },
                        )
                        .into_element(),
                    ]
                };
                managed_row(row, move || tag.with(|tag| tag.name.clone()), actions)
            },
        )
    };
    section(SidebarGroup::Tags, tr("sidebar.tags"), move || {
        view().child(tags()).child(
            ui::sidebar_row(Icon::Plus, tr("sidebar.new_tag"), || false)
                .on_press(move || dialogs.open_new_tag(Vec::new())),
        )
    })
}

/// The smart folders section of both the unified and the account sidebar.
pub(super) fn smart_folders_section(store: Store, nav: Nav) -> impl IntoElement {
    let dialogs = LabelDialogs::ensure();
    let folders = move || {
        each(
            move || store.saved_searches(),
            |saved: &SavedSearch| saved.id,
            move |saved, _| {
                let id = saved.with_untracked(|saved| saved.id);
                let selected = move || nav.unified_mailbox() == Some(Mailbox::SmartFolder(id));
                let current = computed(move || saved.get());
                let row = ui::sidebar_row(
                    Icon::Filter,
                    move || saved.with(|saved| saved.name.clone()),
                    selected,
                )
                .on_press(move || nav.select_mailbox(Mailbox::SmartFolder(id)));
                let actions = move || {
                    [
                        menu_item(Some(Icon::Pencil), tr("mail.smart.edit_menu"), move || {
                            dialogs.open_smart(SmartRequest::Edit(id))
                        })
                        .into_element(),
                        ui::menu_separator().into_element(),
                        ui::danger_menu_item(
                            Some(Icon::Trash),
                            tr("mail.smart.delete_menu"),
                            move || {
                                let saved = current.get();
                                store.run_operation(delete_saved_search(store, saved));
                            },
                        )
                        .into_element(),
                    ]
                };
                managed_row(row, move || saved.with(|saved| saved.name.clone()), actions)
            },
        )
    };
    section(
        SidebarGroup::SmartFolders,
        tr("sidebar.smart_folders"),
        move || {
            view().child(folders()).child(
                ui::sidebar_row(Icon::Plus, tr("sidebar.new_smart_folder"), || false)
                    .on_press(move || dialogs.open_smart(SmartRequest::Create)),
            )
        },
    )
}

async fn delete_tag(store: Store, tag: Tag) {
    let outcome = ui::confirm_destructive(
        nsh_core::t!("mail.tag.delete_title", name = tag.name),
        "mail.tag.delete_consequence",
        "mail.tag.delete",
    )
    .await;
    match outcome {
        Ok(true) => {
            if let Err(error) = store.remove_tag(tag.id).await {
                store.report("notifications.tags", error);
            }
        }
        Ok(false) => {}
        Err(error) => store.report("notifications.tags", error),
    }
}

async fn delete_saved_search(store: Store, saved: SavedSearch) {
    let outcome = ui::confirm_destructive(
        nsh_core::t!("mail.smart.delete_title", name = saved.name),
        "mail.smart.delete_consequence",
        "mail.smart.delete",
    )
    .await;
    match outcome {
        Ok(true) => {
            if let Err(error) = store.remove_saved_search(saved.id).await {
                store.report("notifications.smart_folder", error);
            }
        }
        Ok(false) => {}
        Err(error) => store.report("notifications.smart_folder", error),
    }
}

fn editor_scroll(max_height: Points) -> Scroll {
    scroll()
        .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
        .style_when(|| !ui::is_compact(), |s| s.max_h(max_height))
}

fn tag_dialog(store: Store, state: LabelDialogs, request: TagRequest) -> impl IntoElement {
    let (title, action, editing, messages) = match request {
        TagRequest::Create(messages) => ("mail.tag.new_title", "mail.tag.create", None, messages),
        TagRequest::Rename(id) => (
            "mail.tag.rename_title",
            "mail.tag.save",
            Some(id),
            Vec::new(),
        ),
        TagRequest::Recolor(id) => (
            "mail.tag.color_title",
            "mail.tag.save",
            Some(id),
            Vec::new(),
        ),
    };
    let messages = stored(messages);
    let initial = editing.and_then(|id| store.tag(id)).unwrap_or(Tag {
        id: TagId::new(0),
        name: String::new(),
        color: KeywordHue::Blue,
    });
    let name = signal(initial.name);
    let color = signal(initial.color);
    let busy = signal(false);
    let issue = signal(None::<Message>);
    let owner = Owner::current();
    if let Some(id) = editing {
        effect(move || {
            if store.tag(id).is_none() {
                state.tag.try_set(None);
            }
        });
    }
    let close = move || {
        if !busy.get_untracked() {
            state.tag.set(None);
        }
    };
    let save = move || {
        if busy.get_untracked() {
            return;
        }
        let trimmed = name.get_untracked().trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let pick = color.get_untracked();
        let messages = messages.get();
        let tag_name = trimmed.clone();
        batch(|| {
            busy.set(true);
            issue.set(None);
        });
        store.run_operation(async move {
            let result = match editing {
                Some(id) => store.update_tag(id, trimmed, pick).await,
                None => store.add_tag(trimmed.clone(), pick).await,
            };
            if owner.is_live() {
                batch(|| {
                    busy.try_set(false);
                    match result {
                        Ok(()) => {
                            if editing.is_none() {
                                store.remember_new_tag(tag_name, messages);
                            }
                            state.tag.try_set(None);
                        }
                        Err(error) => {
                            issue.try_set(Some(error));
                        }
                    }
                });
            } else if let Err(error) = result {
                store.report("notifications.tags", error);
            }
        });
    };
    let content = view()
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(ui::dialog_title_with_disabled_close(
            tr(title),
            move || busy.get(),
            close,
        ))
        .child(
            editor_scroll(px(460.0)).child(
                ui::dialog_body()
                    .gap_3()
                    .child(
                        ui::text_field("mail.tag.name", name)
                            .auto_focus()
                            .disabled(move || busy.get())
                            .on_edit(move || issue.set(None))
                            .on_submit(save),
                    )
                    .child(
                        view()
                            .gap_1p5()
                            .child(ui::caption(tr("mail.tag.color")))
                            .child(ui::hue_swatches(
                                "mail.tag.color",
                                move || color.get(),
                                move || busy.get(),
                                move |pick: KeywordHue| {
                                    batch(|| {
                                        color.set(pick);
                                        issue.set(None);
                                    });
                                },
                            )),
                    )
                    .child(dynamic(move || {
                        issue
                            .get()
                            .map(|message| ui::inline_error(move || message.text()).into_element())
                    })),
            ),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(move || busy.get())
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr(action))
                        .disabled(move || busy.get() || name.with(|name| name.trim().is_empty()))
                        .on_press(save),
                ),
        ));
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn smart_dialog(store: Store, state: LabelDialogs, request: SmartRequest) -> impl IntoElement {
    let current = match request {
        SmartRequest::Create => None,
        SmartRequest::Edit(id) => store.saved_search(id),
    };
    let editing = match request {
        SmartRequest::Create => None,
        SmartRequest::Edit(id) => Some(id),
    };
    let base = current.as_ref().map(|saved| saved.search.clone());
    let criteria = base
        .as_ref()
        .map(|search| search.criteria.clone())
        .unwrap_or_default();
    let initial_scope = base
        .as_ref()
        .map(|search| search.scope)
        .unwrap_or(SearchScope::All);
    let name = signal(
        current
            .as_ref()
            .map(|saved| saved.name.clone())
            .unwrap_or_default(),
    );
    let text = signal(criteria.text.clone().unwrap_or_default());
    let from = signal(criteria.from.clone().unwrap_or_default());
    let to = signal(criteria.to.clone().unwrap_or_default());
    let subject = signal(criteria.subject.clone().unwrap_or_default());
    let unread = signal(criteria.unread == Some(true));
    let starred = signal(criteria.flagged == Some(true));
    let attachments = signal(criteria.has_attachments == Some(true));
    let tag = signal(criteria.tag);
    let account = signal(match initial_scope {
        SearchScope::Account(id) => AccountScope::Account(id),
        SearchScope::All => AccountScope::All,
        SearchScope::Mailbox(_) | SearchScope::Role(_) => AccountScope::Keep,
    });
    let busy = signal(false);
    let issue = signal(None::<Message>);
    let owner = Owner::current();
    let title = match request {
        SmartRequest::Create => "mail.smart.new_title",
        SmartRequest::Edit(_) => "mail.smart.edit_title",
    };
    let action = match request {
        SmartRequest::Create => "mail.smart.create",
        SmartRequest::Edit(_) => "mail.smart.save",
    };
    if let Some(id) = editing {
        effect(move || {
            if store.saved_search(id).is_none() {
                state.smart.try_set(None);
            }
        });
    }
    let close = move || {
        if !busy.get_untracked() {
            state.smart.set(None);
        }
    };
    let save = Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        let trimmed = name.get_untracked().trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let existing = base
            .as_ref()
            .map(|search| search.criteria.clone())
            .unwrap_or_default();
        let edit_text = |value: String, original: &Option<String>| {
            if original.as_deref() == Some(value.as_str()) {
                original.clone()
            } else {
                non_empty(value)
            }
        };
        let edit_toggle = |value: bool, original: Option<bool>| {
            if value == (original == Some(true)) {
                original
            } else if value {
                Some(true)
            } else {
                None
            }
        };
        let selected_tag = tag.get_untracked().filter(|id| store.tag(*id).is_some());
        let criteria = SearchCriteria {
            text: edit_text(text.get_untracked(), &existing.text),
            from: edit_text(from.get_untracked(), &existing.from),
            to: edit_text(to.get_untracked(), &existing.to),
            subject: edit_text(subject.get_untracked(), &existing.subject),
            unread: edit_toggle(unread.get_untracked(), existing.unread),
            flagged: edit_toggle(starred.get_untracked(), existing.flagged),
            has_attachments: edit_toggle(attachments.get_untracked(), existing.has_attachments),
            tag: selected_tag,
            ..existing.clone()
        };
        let scope = match account.get_untracked() {
            AccountScope::Keep => initial_scope,
            AccountScope::All => SearchScope::All,
            AccountScope::Account(id) => SearchScope::Account(id),
        };
        let search = Search {
            scope,
            criteria,
            remote: base.as_ref().is_some_and(|search| search.remote),
            limit: base.as_ref().map_or(50, |search| search.limit),
            cursor: None,
        };
        batch(|| {
            busy.set(true);
            issue.set(None);
        });
        store.run_operation(async move {
            let result = match editing {
                Some(id) => store.update_saved_search(id, trimmed, search).await,
                None => store.add_saved_search(trimmed, search).await,
            };
            if owner.is_live() {
                batch(|| {
                    busy.try_set(false);
                    match result {
                        Ok(()) => {
                            state.smart.try_set(None);
                        }
                        Err(error) => {
                            issue.try_set(Some(error));
                        }
                    }
                });
            } else if let Err(error) = result {
                store.report("notifications.smart_folder", error);
            }
        });
    });
    let submit_field = {
        let save = Rc::clone(&save);
        move || save()
    };
    let submit_button = {
        let save = Rc::clone(&save);
        move || save()
    };
    let tag_label = move || {
        let picked = match tag.get() {
            None => nsh_core::t!("mail.smart.any_tag"),
            Some(id) => store
                .tag(id)
                .map_or_else(|| nsh_core::t!("mail.smart.missing_tag"), |tag| tag.name),
        };
        SharedString::from(picked)
    };
    let tag_menu = ui::menu(
        ui::dropdown_field_trigger(tag_label, tr("mail.smart.tag"), move || !busy.get()),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("mail.smart.any_tag"),
            move || tag.get().is_none(),
            move || tag.set(None),
        )
        .disabled(busy),
    )
    .children(store.tags().into_iter().map(move |option| {
        let id = option.id;
        let label = option.name;
        ui::check_menu_item(
            move || label.clone(),
            move || tag.get() == Some(id),
            move || tag.set(Some(id)),
        )
        .disabled(busy)
    }));
    let account_label = move || {
        let picked = match account.get() {
            AccountScope::Keep => nsh_core::t!("mail.smart.keep_scope"),
            AccountScope::All => nsh_core::t!("mail.all_accounts"),
            AccountScope::Account(id) => store
                .accounts()
                .into_iter()
                .find(|account| account.id == id)
                .map_or_else(
                    || nsh_core::t!("mail.all_accounts"),
                    |account| account.label().to_owned(),
                ),
        };
        SharedString::from(picked)
    };
    let account_menu = ui::menu(
        ui::dropdown_field_trigger(account_label, tr("mail.smart.account"), move || !busy.get()),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("mail.all_accounts"),
            move || account.get() == AccountScope::All,
            move || account.set(AccountScope::All),
        )
        .disabled(busy),
    )
    .children(store.accounts().into_iter().map(move |option| {
        let id = option.id;
        let label = option.label().to_owned();
        ui::check_menu_item(
            move || label.clone(),
            move || account.get() == AccountScope::Account(id),
            move || account.set(AccountScope::Account(id)),
        )
        .disabled(busy)
    }));
    let disabled_busy = move || busy.get();
    let content = view()
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(ui::dialog_title_with_disabled_close(
            tr(title),
            move || busy.get(),
            close,
        ))
        .child(
            editor_scroll(px(540.0)).child(
                ui::dialog_body()
                    .gap_3()
                    .child(
                        ui::text_field("mail.smart.name", name)
                            .auto_focus()
                            .disabled(disabled_busy)
                            .on_edit(move || issue.set(None))
                            .on_submit(submit_field),
                    )
                    .child(
                        ui::text_field("mail.smart.text", text)
                            .optional()
                            .disabled(disabled_busy)
                            .on_edit(move || issue.set(None)),
                    )
                    .child(
                        view()
                            .flex_row()
                            .gap_3()
                            .child(
                                view().flex_1().min_w(px(0.0)).child(
                                    ui::text_field("mail.smart.from", from)
                                        .code()
                                        .optional()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                ),
                            )
                            .child(
                                view().flex_1().min_w(px(0.0)).child(
                                    ui::text_field("mail.smart.to", to)
                                        .code()
                                        .optional()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                ),
                            ),
                    )
                    .child(
                        ui::text_field("mail.smart.subject", subject)
                            .optional()
                            .disabled(disabled_busy)
                            .on_edit(move || issue.set(None)),
                    )
                    .child(
                        view()
                            .gap_1p5()
                            .child(ui::caption(tr("mail.smart.tag")))
                            .child(tag_menu),
                    )
                    .child(
                        view()
                            .gap_1p5()
                            .child(ui::caption(tr("mail.smart.account")))
                            .child(account_menu),
                    )
                    .child(
                        view().gap_0p5().children(
                            [
                                ("mail.smart.unread", unread),
                                ("mail.smart.starred", starred),
                                ("mail.smart.attachments", attachments),
                            ]
                            .map(|(label, value)| {
                                ui::switch_row(
                                    label,
                                    None,
                                    move || value.get(),
                                    move |next| value.set(next),
                                )
                                .disabled(busy)
                            }),
                        ),
                    )
                    .child(dynamic(move || {
                        issue
                            .get()
                            .map(|message| ui::inline_error(move || message.text()).into_element())
                    })),
            ),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(disabled_busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr(action))
                        .disabled(move || busy.get() || name.with(|name| name.trim().is_empty()))
                        .on_press(submit_button),
                ),
        ));
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
