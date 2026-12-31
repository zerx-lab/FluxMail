//! The same local criteria can be run immediately or saved as a smart folder.

mod dates;
mod groups;
mod server;

use dates::DateFilter;
use fluxmail_proto::{
    AccountId, LocalMailCoverage, SavedSearchId, Search, SearchCriteria, SearchScope,
};
use nsh_core::prelude::*;
pub(super) use server::Run;
use std::{collections::HashMap, rc::Rc};

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

pub(super) enum Editor {
    Create,
    Edit(SavedSearchId),
    Find {
        initial: Rc<Search>,
        apply: Rc<dyn Fn(Run)>,
    },
}

/// What the account field of the smart folder editor stands for: a scope the
/// editor cannot show is kept as it was until the person picks another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountScope {
    Keep,
    All,
    Account(AccountId),
}

impl AccountScope {
    fn scope(self, initial: SearchScope) -> SearchScope {
        match self {
            Self::Keep => initial,
            Self::All => SearchScope::All,
            Self::Account(id) => SearchScope::Account(id),
        }
    }
}

/// Keep the short name for distinct accounts. Namesakes need the same
/// identifying address on the selected field and in the menu.
fn account_options(store: Store) -> Vec<(AccountId, String)> {
    let accounts = store.accounts();
    let mut occurrences = HashMap::new();
    for entry in &accounts {
        *occurrences
            .entry(entry.label().trim().to_ascii_lowercase())
            .or_insert(0_u32) += 1;
    }
    accounts
        .iter()
        .map(|entry| {
            let name = entry.label().trim();
            let repeated = occurrences
                .get(&name.to_ascii_lowercase())
                .is_some_and(|count| *count > 1);
            let label = if name.is_empty() || name.eq_ignore_ascii_case(entry.address.as_str()) {
                entry.address.to_string()
            } else if repeated {
                format!("{name} · {}", entry.address)
            } else {
                name.to_owned()
            };
            (entry.id, label)
        })
        .collect()
}

pub(super) fn dialog(
    store: Store,
    mode: Editor,
    dismiss: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::defer_form_sync();
    let (current, editing, initial, apply) = match mode {
        Editor::Create => (None, None, None, None),
        Editor::Edit(id) => (store.saved_search(id), Some(id), None, None),
        Editor::Find { initial, apply } => {
            (None, None, Some(initial.as_ref().clone()), Some(apply))
        }
    };
    let finding = apply.is_some();
    let base = initial.or_else(|| current.as_ref().map(|saved| saved.search.clone()));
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
    let body = signal(criteria.body.clone().unwrap_or_default());
    let filename = signal(criteria.attachment_name.clone().unwrap_or_default());
    let media = signal(criteria.attachment_type.clone().unwrap_or_default());
    let keyword = signal(criteria.keyword.clone().unwrap_or_default());
    let zone = ui::local_zone();
    let dates = DateFilter::new(&criteria);
    let unread = signal(criteria.unread);
    let starred = signal(criteria.flagged);
    let attachments = signal(criteria.has_attachments);
    let original = signal(criteria.local_original);
    let tag = signal(criteria.tag);
    let account = signal(match initial_scope {
        SearchScope::Account(id) => AccountScope::Account(id),
        SearchScope::All => AccountScope::All,
        SearchScope::Mailbox(_) | SearchScope::Role(_) => AccountScope::Keep,
    });
    let options = computed(move || account_options(store));
    let available = computed(move || match account.get().scope(initial_scope) {
        SearchScope::Account(id) => {
            options.with(|options| options.iter().any(|(known, _)| id == *known))
        }
        SearchScope::Mailbox(id) => store.folder_account(id).is_some(),
        SearchScope::All | SearchScope::Role(_) => true,
    });
    let server = server::Choice::new(
        store,
        move || account.get().scope(initial_scope),
        move || {
            !finding
                || SearchCriteria {
                    tag: tag.get(),
                    local_original: original.get(),
                    attachment_name: Some(filename.get()),
                    attachment_type: Some(media.get()),
                    ..Default::default()
                }
                .local_only()
        },
    );
    // A remote smart folder from a backup keeps its explicit setting,
    // but editing its scope never transfers that permission.
    let was_remote = current.as_ref().is_some_and(|saved| saved.search.remote);
    let keep_remote = signal(was_remote);
    let select_account = move |next| {
        if account.get_untracked() != next {
            batch(|| {
                server.reset();
                keep_remote.set(false);
                account.set(next);
            });
        }
    };
    let busy = signal(false);
    let groups = groups::Panel::new(store);
    let issue = signal(None::<Message>);
    let owner = Owner::current();
    let (title, action) = if finding {
        ("mail.advanced.title", "mail.advanced.search")
    } else if editing.is_some() {
        ("mail.smart.edit_title", "mail.smart.save")
    } else {
        ("mail.smart.new_title", "mail.smart.create")
    };
    if let Some(id) = editing {
        effect(move || {
            if store.saved_search(id).is_none() {
                dismiss();
            }
        });
    }
    let close = move || {
        if groups.active() {
            groups.back();
        } else if !busy.get_untracked() {
            dismiss();
        }
    };
    let save = Rc::new(move |group: bool| {
        if busy.get_untracked() || groups.active() || !group && !available.get_untracked() {
            return;
        }
        let trimmed = name.get_untracked().trim().to_owned();
        if !finding && trimmed.is_empty() {
            return;
        }
        let mut existing = base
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
        if let Err(reason) = dates.apply(&mut existing, &zone) {
            issue.set(Some(Message::Label(reason)));
            return;
        }
        if attachments.get_untracked() == Some(false)
            && (!filename.get_untracked().trim().is_empty()
                || !media.get_untracked().trim().is_empty())
        {
            issue.set(Some(Message::Label("mail.advanced.conflict")));
            return;
        }
        let selected_tag = tag.get_untracked().filter(|id| store.tag(*id).is_some());
        let criteria = SearchCriteria {
            text: edit_text(text.get_untracked(), &existing.text),
            from: edit_text(from.get_untracked(), &existing.from),
            to: edit_text(to.get_untracked(), &existing.to),
            subject: edit_text(subject.get_untracked(), &existing.subject),
            body: edit_text(body.get_untracked(), &existing.body),
            attachment_name: edit_text(filename.get_untracked(), &existing.attachment_name),
            attachment_type: edit_text(media.get_untracked(), &existing.attachment_type),
            keyword: edit_text(keyword.get_untracked(), &existing.keyword),
            unread: unread.get_untracked(),
            flagged: starred.get_untracked(),
            has_attachments: attachments.get_untracked(),
            local_original: original.get_untracked(),
            tag: selected_tag,
            ..existing
        };
        let scope = account.get_untracked().scope(initial_scope);
        let search = Search {
            scope,
            criteria,
            remote: keep_remote.get_untracked() && scope == initial_scope,
            limit: base.as_ref().map_or(50, |search| search.limit),
            cursor: None,
        };
        if group && finding {
            server.reset();
            issue.set(None);
            groups.open(search);
            return;
        }
        let apply = if let Some(apply) = &apply {
            match server.prepare(search.clone()) {
                Ok(run) => Some((Rc::clone(apply), run)),
                Err(reason) => {
                    issue.set(Some(Message::Label(reason)));
                    return;
                }
            }
        } else {
            None
        };
        if trimmed.is_empty()
            && let Some((apply, run)) = apply
        {
            batch(|| {
                apply(run);
                dismiss();
            });
            return;
        }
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
                            if let Some((apply, run)) = apply {
                                apply(run);
                            }
                            dismiss();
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
        move || save(false)
    };
    let submit_button = {
        let save = Rc::clone(&save);
        move || save(false)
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
        if !available.get() {
            return SharedString::from(nsh_core::t!("search.coverage.unavailable"));
        }
        let picked = match account.get() {
            AccountScope::Keep => nsh_core::t!("mail.smart.keep_scope"),
            AccountScope::All => nsh_core::t!("mail.all_accounts"),
            AccountScope::Account(id) => options.with(|options| {
                options
                    .iter()
                    .find(|(known, _)| *known == id)
                    .map(|(_, label)| label.clone())
                    .unwrap_or_else(|| nsh_core::t!("search.coverage.unavailable"))
            }),
        };
        SharedString::from(picked)
    };
    let account_menu = dynamic(move || {
        ui::menu(
            ui::dropdown_field_trigger(account_label, tr("mail.smart.account"), move || {
                !busy.get()
            }),
            false,
        )
        .child(
            ui::check_menu_item(
                tr("mail.all_accounts"),
                move || account.get() == AccountScope::All,
                move || select_account(AccountScope::All),
            )
            .disabled(busy),
        )
        .children(options.get().into_iter().map(move |(id, label)| {
            ui::check_menu_item(
                move || label.clone(),
                move || account.get() == AccountScope::Account(id),
                move || select_account(AccountScope::Account(id)),
            )
            .disabled(busy)
        }))
    });
    let counts = Coverage::new(store, move || {
        available.get().then(|| account.get().scope(initial_scope))
    });
    let disabled_busy = move || busy.get();
    let content = view()
        .style_when(move || groups.active(), |s| s.hidden())
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(ui::dialog_title_with_disabled_close(
            tr(title),
            move || busy.get(),
            close,
        ))
        .child(
            scroll()
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(510.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(finding.then(|| {
                            ui::note(move || {
                                if server.checked() {
                                    nsh_core::t!("search.server.once")
                                } else {
                                    nsh_core::t!("mail.advanced.local")
                                }
                            })
                        }))
                        .child({
                            let mut words = ui::form();
                            if !finding {
                                words = words.row(
                                    ui::text_field("mail.smart.name", name)
                                        .inline()
                                        .auto_focus()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None))
                                        .on_submit(submit_field),
                                );
                            }
                            let field = ui::text_field("mail.smart.text", text)
                                .inline()
                                .disabled(disabled_busy)
                                .on_edit(move || issue.set(None));
                            words
                                .row(if finding { field.auto_focus() } else { field })
                                .row(
                                    ui::text_field("mail.smart.from", from)
                                        .inline()
                                        .code()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                )
                                .row(
                                    ui::text_field("mail.smart.to", to)
                                        .inline()
                                        .code()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                )
                                .row(
                                    ui::text_field("mail.smart.subject", subject)
                                        .inline()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                )
                                .row(
                                    ui::text_field("mail.advanced.body", body)
                                        .inline()
                                        .disabled(disabled_busy),
                                )
                        })
                        .child({
                            let scope = ui::form()
                                .row(ui::setting(tr("mail.smart.tag")).field(tag_menu))
                                .row(ui::setting(tr("mail.smart.account")).field(account_menu));
                            if finding {
                                scope.row(server.control(busy))
                            } else {
                                scope
                            }
                        })
                        .child(was_remote.then(|| {
                            ui::note(move || {
                                if keep_remote.get() {
                                    nsh_core::t!("search.server.saved_remote")
                                } else {
                                    nsh_core::t!("search.server.saved_local")
                                }
                            })
                        }))
                        .child(ui::note(move || {
                            if available.get() {
                                counts.text()
                            } else {
                                nsh_core::t!("search.coverage.choose_scope")
                            }
                        }))
                        .child(finding.then(|| {
                            ui::button(Variant::Outline, tr("search.group.open"))
                                .disabled(busy)
                                .on_press(move || save(true))
                                .into_element()
                        }))
                        .child(dates.fields(busy, issue))
                        .child({
                            let more = ui::form()
                                .row(choice(
                                    "mail.advanced.read",
                                    unread,
                                    ["mail.advanced.unread", "mail.advanced.seen"],
                                    busy,
                                ))
                                .row(choice(
                                    "mail.advanced.star",
                                    starred,
                                    ["mail.advanced.starred", "mail.advanced.unstarred"],
                                    busy,
                                ))
                                .row(choice(
                                    "mail.advanced.files",
                                    attachments,
                                    ["mail.smart.attachments", "mail.advanced.no_files"],
                                    busy,
                                ))
                                .row(
                                    choice(
                                        "mail.advanced.original.status",
                                        original,
                                        [
                                            "mail.advanced.original.ready",
                                            "mail.advanced.original.missing",
                                        ],
                                        busy,
                                    )
                                    .hint(move || {
                                        original.get().map_or_else(String::new, |_| {
                                            nsh_core::t!("mail.advanced.original.hint")
                                        })
                                    }),
                                )
                                .row(
                                    ui::text_field("mail.advanced.filename", filename)
                                        .inline()
                                        .code()
                                        .disabled(disabled_busy),
                                )
                                .row(
                                    ui::text_field("mail.advanced.media", media)
                                        .inline()
                                        .code()
                                        .disabled(disabled_busy),
                                )
                                .row(
                                    ui::text_field("mail.advanced.keyword", keyword)
                                        .inline()
                                        .code()
                                        .disabled(disabled_busy),
                                );
                            if finding {
                                more.row(
                                    ui::text_field("mail.advanced.save", name)
                                        .inline()
                                        .disabled(disabled_busy)
                                        .on_edit(move || issue.set(None)),
                                )
                            } else {
                                more
                            }
                        })
                        .child(when(
                            move || server.checked() && name.with(|name| !name.trim().is_empty()),
                            || ui::note(tr("search.server.saved_local")),
                        )),
                ),
        )
        .child(dynamic(move || {
            issue.get().map(|message| {
                view()
                    .px_5()
                    .pb_2()
                    .child(ui::inline_error(move || message.text()))
                    .into_element()
            })
        }))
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
                    ui::button(Variant::Primary, move || {
                        let save = finding && name.with(|value| !value.trim().is_empty());
                        if server.checked() {
                            if save {
                                nsh_core::t!("search.server.save")
                            } else {
                                nsh_core::t!("search.server.run")
                            }
                        } else if save {
                            nsh_core::t!("mail.advanced.save_and_search")
                        } else {
                            nsh_core::t!(action)
                        }
                    })
                    .disabled(move || {
                        busy.get()
                            || !available.get()
                            || (!finding && name.with(|name| name.trim().is_empty()))
                    })
                    .on_press(submit_button),
                ),
        ));
    ui::modal(
        tr(title),
        ui::FORM_DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        view()
            .style_when(ui::is_compact, |s| s.flex_1())
            .min_h(px(0.0))
            .child(content)
            .child(when(move || groups.active(), move || groups.body(dismiss))),
    )
}

#[derive(Clone, Copy, PartialEq)]
struct CoverageKey {
    scope: SearchScope,
    revision: u64,
}

/// A search and its editor count copies in the same scope. A count is
/// independent of the terms and pagination, but indexing and older mail
/// can change it even while the list stays empty.
#[derive(Clone, Copy)]
pub(super) struct Coverage {
    key: Memo<Option<CoverageKey>>,
    counts: Resource<(CoverageKey, LocalMailCoverage), Message>,
}

impl Coverage {
    pub(super) fn new(store: Store, scope: impl Fn() -> Option<SearchScope> + 'static) -> Self {
        // The store already coalesces bursts of delivery and index events
        // into mail revisions. Paging the same scope reuses this count.
        let key = computed(move || {
            Some(CoverageKey {
                scope: scope()?,
                revision: store.mail_revision(),
            })
        });
        let counts = resource(
            move || key.get(),
            move |key, _| async move {
                store
                    .local_mail_coverage(key.scope)
                    .await
                    .map(|held| (key, held))
            },
        );
        Self { key, counts }
    }

    pub(super) fn current(self) -> Option<LocalMailCoverage> {
        let key = self.key.get()?;
        let (loaded, held) = self.counts.get()?;
        (key == loaded && self.counts.error().is_none()).then_some(held)
    }

    pub(super) fn text(self) -> String {
        if self.counts.loading() {
            return nsh_core::t!("mail.advanced.counting");
        }
        let Some(held) = self.current() else {
            return nsh_core::t!("mail.advanced.no_count");
        };
        let mut line = nsh_core::t!(
            "mail.advanced.counts",
            messages = held.messages,
            indexed = held.indexed,
            originals = held.originals
        );
        if held.incomplete_folders > 0 {
            line.push(' ');
            line.push_str(&nsh_core::t!(
                "mail.advanced.history",
                count = held.incomplete_folders
            ));
        }
        line
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn choice(
    title: &'static str,
    selection: Signal<Option<bool>>,
    options: [&'static str; 2],
    busy: Signal<bool>,
) -> ui::Setting {
    let [yes, no] = options;
    let current = move || {
        let key = match selection.get() {
            None => "mail.advanced.either",
            Some(true) => yes,
            Some(false) => no,
        };
        SharedString::from(nsh_core::t!(key))
    };
    ui::setting(tr(title)).field(
        ui::menu(
            ui::dropdown_field_trigger(current, tr(title), move || !busy.get()),
            false,
        )
        .children(
            [
                (None, "mail.advanced.either"),
                (Some(true), yes),
                (Some(false), no),
            ]
            .map(|(value, key)| {
                ui::check_menu_item(
                    tr(key),
                    move || selection.get() == value,
                    move || selection.set(value),
                )
                .disabled(busy)
            }),
        ),
    )
}
