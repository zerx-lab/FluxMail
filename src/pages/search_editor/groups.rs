//! Limit an advanced search to an explicit set of personal or delegated
//! mailboxes. The editor keeps its criteria while the person compares results.
mod results;

use crate::{
    i18n::tr,
    nav::{Nav, ensure_nav},
    store::{
        Store,
        search_groups::{Defaults, Group, MailboxKey, needs_default},
    },
    ui::{self, ButtonSize, Variant},
};
use fluxmail_proto::{Account, AccountId, Search, ServerSettings};
use nsh_core::prelude::*;
use std::rc::Rc;

use results::Bucket;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Closed,
    Choose,
    Summary,
    Mailbox(AccountId),
}

#[derive(Clone, Copy)]
pub(super) struct Panel {
    store: Store,
    nav: Nav,
    owner: Owner,
    page: Signal<Page>,
    query: Signal<Option<Rc<Search>>>,
    defaults: Signal<Defaults>,
    resolving: Signal<bool>,
    editing: Signal<Option<Group>>,
    name: Signal<String>,
    selected: Signal<Vec<MailboxKey>>,
    results: Signal<Vec<Bucket>>,
    confirming: Signal<bool>,
    issue: Signal<Option<&'static str>>,
    saved: Signal<bool>,
}

fn target(account: &Account) -> String {
    if needs_default(account) {
        return nsh_core::t!(
            "search.group.no_default",
            address = account.address.as_str()
        );
    }
    let delegated = match &account.settings {
        Some(ServerSettings::Graph(value)) => value.mailbox.as_ref().map(ToString::to_string),
        Some(ServerSettings::Jmap(value)) => value.account_id.as_ref().map(|id| {
            crate::mail_security::clean_invisible_text(id).replace(char::is_control, " ")
        }),
        _ => None,
    };
    match delegated {
        Some(mailbox) => nsh_core::t!(
            "search.group.delegate",
            address = account.address.to_string(),
            mailbox = mailbox
        ),
        None => account.address.to_string(),
    }
}

impl Panel {
    pub(super) fn new(store: Store) -> Self {
        Self {
            store,
            nav: ensure_nav(),
            owner: Owner::current(),
            page: signal(Page::Closed),
            query: signal(None),
            defaults: signal(Defaults::default()),
            resolving: signal(false),
            editing: signal(None),
            name: signal(String::new()),
            selected: signal(Vec::new()),
            results: signal(Vec::new()),
            confirming: signal(false),
            issue: signal(None),
            saved: signal(false),
        }
    }

    pub(super) fn active(self) -> bool {
        self.page.get() != Page::Closed
    }

    pub(super) fn open(self, mut query: Search) {
        query.remote = false;
        query.cursor = None;
        query.limit = 50;
        let query = Rc::new(query);
        self.query.set(Some(Rc::clone(&query)));
        self.defaults.set(Defaults::default());
        let resolving = self.store.accounts().iter().any(needs_default);
        self.resolving.set(resolving);
        if resolving {
            self.owner.run(|| {
                spawn(async move {
                    let defaults = Defaults::read(self.store).await;
                    if self.query.with_untracked(|open| {
                        open.as_ref()
                            .is_some_and(|current| Rc::ptr_eq(current, &query))
                    }) {
                        self.defaults.set(defaults);
                        self.resolving.set(false);
                    }
                })
            });
        }
        self.choose(None);
        self.page.set(Page::Choose);
    }

    fn accounts(self) -> Vec<Account> {
        self.defaults.with(|defaults| defaults.accounts(self.store))
    }

    fn choose(self, group: Option<Group>) {
        batch(|| {
            self.issue.set(None);
            self.saved.set(false);
            self.name.set(
                group
                    .as_ref()
                    .map(|group| group.name.clone())
                    .unwrap_or_default(),
            );
            let accounts = self.accounts();
            let mut members = group
                .as_ref()
                .map(|group| group.members.clone())
                .unwrap_or_default();
            members.retain(|key| {
                accounts
                    .iter()
                    .any(|a| !needs_default(a) && MailboxKey::of(a) == *key)
            });
            self.selected.set(members);
            self.editing.set(group);
        });
    }

    pub(super) fn back(self) {
        if self.confirming.get_untracked() {
            return;
        }
        self.issue.set(None);
        let next = match self.page.get_untracked() {
            Page::Closed | Page::Choose => {
                self.query.set(None);
                self.choose(None);
                Page::Closed
            }
            Page::Summary => {
                self.results.set(Vec::new());
                Page::Choose
            }
            Page::Mailbox(id) => {
                self.leave_mailbox(id);
                Page::Summary
            }
        };
        self.page.set(next);
    }

    // A mailbox may be removed or delegated elsewhere while the editor is
    // open. Discard just those keys and ask the person to review the result.
    fn reviewed_selection(self) -> Option<Vec<MailboxKey>> {
        let mut members = self.selected.get_untracked();
        let previous = members.len();
        let accounts = self.accounts();
        members.retain(|key| {
            accounts
                .iter()
                .any(|a| !needs_default(a) && MailboxKey::of(a) == *key)
        });
        if members.len() != previous {
            if self.page.get_untracked() == Page::Summary {
                self.back();
            }
            self.selected.set(members);
            self.saved.set(false);
            self.issue.set(Some("search.group.changed"));
            None
        } else {
            Some(members)
        }
    }

    fn persist(self) {
        let Some(members) = self.reviewed_selection() else {
            return;
        };
        let next = Group {
            name: self.name.get_untracked().trim().to_owned(),
            members,
        };
        let previous = self.editing.get_untracked();
        match self.store.change_search_group(
            &self.defaults.get_untracked(),
            previous.as_ref(),
            Some(next.clone()),
        ) {
            Ok(()) => {
                self.choose(Some(next));
                self.saved.set(true);
            }
            Err(reason) => self.issue.set(Some(reason)),
        }
    }

    fn remove(self) {
        let Some(previous) = self.editing.get_untracked() else {
            return;
        };
        self.confirming.set(true);
        self.owner.run(|| {
            spawn(async move {
                let answer = ui::confirm_destructive_text(
                    nsh_core::t!("search.group.remove_title", name = previous.name),
                    nsh_core::t!("search.group.remove_hint"),
                    "search.group.remove",
                )
                .await;
                self.confirming.set(false);
                match answer {
                    Ok(true) => match self.store.change_search_group(
                        &self.defaults.get_untracked(),
                        Some(&previous),
                        None,
                    ) {
                        Ok(()) => self.choose(None),
                        Err(reason) => self.issue.set(Some(reason)),
                    },
                    Ok(false) => {}
                    Err(_) => self.issue.set(Some("search.group.save_failed")),
                }
            })
        });
    }

    fn group_menu(self) -> impl IntoElement {
        dynamic(move || {
            let groups = self.store.search_groups();
            if groups.is_empty() || self.resolving.get() {
                return None;
            }
            let options = std::iter::once(ui::option(None, "search.group.new"))
                .chain(
                    groups
                        .iter()
                        .enumerate()
                        .map(|(i, group)| ui::option_label(Some(i), group.name.clone().into())),
                )
                .collect();
            let entries = stored(groups);
            Some(ui::select(
                "search.group.saved",
                options,
                move || {
                    self.editing.with(|current| {
                        entries.with(|groups| {
                            groups
                                .iter()
                                .position(|item| Some(item) == current.as_ref())
                        })
                    })
                },
                move |next| {
                    self.choose(next.and_then(|i| entries.with(|groups| groups.get(i).cloned())))
                },
            ))
        })
    }

    fn member_list(self) -> impl IntoElement {
        let accounts = computed(move || self.accounts());
        list(
            move || accounts.with(Vec::len),
            move |at| {
                let row = move || accounts.with(|accounts| accounts.get(at.index()).cloned());
                view().px_3().child(ui::composer::recipient_check_row(
                    move || row().map(|a| a.label().to_owned()).unwrap_or_default(),
                    move || row().as_ref().map(target).unwrap_or_default(),
                    move || {
                        row().is_some_and(|a| {
                            self.selected
                                .with(|keys| keys.contains(&MailboxKey::of(&a)))
                        })
                    },
                    move || self.confirming.get() || row().as_ref().is_none_or(needs_default),
                    move || {
                        if let Some(account) = row() {
                            let key = MailboxKey::of(&account);
                            self.selected.update(|keys| {
                                if keys.contains(&key) {
                                    keys.retain(|other| *other != key)
                                } else {
                                    keys.push(key)
                                }
                            });
                            self.issue.set(None);
                            self.saved.set(false);
                        }
                    },
                ))
            },
        )
        .keys(move || {
            accounts.with(|accounts| accounts.iter().map(|a| a.id.get()).collect::<Vec<_>>())
        })
        .estimated_item_size(px(48.0))
        .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
        .style_when(|| !ui::is_compact(), |s| s.h(px(210.0)))
    }

    fn choose_body(self) -> AnyElement {
        let missing = computed(move || {
            self.editing.with(|group| {
                group
                    .as_ref()
                    .map_or(0, |group| group.missing(&self.accounts()))
            })
        });
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(
                view()
                    .px_5()
                    .pt_3()
                    .gap_2()
                    .child(ui::note(tr("search.group.hint")))
                    .child(when(self.resolving, || {
                        ui::note(tr("search.group.resolving"))
                    }))
                    .child(self.group_menu())
                    .child(
                        ui::text_field("search.group.name", self.name).on_edit(move || {
                            self.saved.set(false);
                            self.issue.set(None);
                        }),
                    )
                    .child(when(
                        move || missing.get() > 0,
                        move || {
                            ui::inline_error(move || {
                                nsh_core::t!("search.group.missing", count = missing.get())
                            })
                        },
                    ))
                    .child(when(self.saved, || ui::note(tr("search.group.saved_note")))),
            )
            .child(self.member_list())
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_2()
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Md, move || {
                            tr(if self.editing.with(Option::is_some) {
                                "search.group.update"
                            } else {
                                "search.group.save"
                            })()
                        })
                        .disabled(move || {
                            self.confirming.get()
                                || self.selected.with(Vec::is_empty)
                                || self.name.with(|name| name.trim().is_empty())
                        })
                        .on_press(move || self.persist()),
                    )
                    .child(when(
                        move || self.editing.with(Option::is_some),
                        move || {
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Md,
                                tr("search.group.remove"),
                            )
                            .disabled(self.confirming)
                            .on_press(move || self.remove())
                        },
                    )),
            )
            .into_element()
    }

    pub(super) fn body(self, dismiss: impl Fn() + Copy + 'static) -> impl IntoElement {
        let title = move || {
            tr(match self.page.get() {
                Page::Summary => "search.group.summary",
                Page::Mailbox(_) => "search.group.results",
                _ => "search.group.title",
            })()
        };
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(ui::dialog_title_with_disabled_close(
                title,
                move || self.confirming.get(),
                move || self.back(),
            ))
            .child(dynamic(move || {
                let page = self.page.get();
                untracked(move || match page {
                    Page::Closed => None,
                    Page::Choose => Some(self.choose_body()),
                    Page::Summary => Some(self.summary()),
                    Page::Mailbox(id) => Some(self.details(id, dismiss)),
                })
            }))
            .child(dynamic(move || {
                self.issue
                    .get()
                    .map(|reason| view().px_5().pb_2().child(ui::inline_error(tr(reason))))
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Md, tr("search.group.back"))
                            .disabled(self.confirming)
                            .on_press(move || self.back()),
                    )
                    .child(dynamic(move || match self.page.get() {
                        Page::Choose => Some(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Md,
                                tr("search.group.local"),
                            )
                            .disabled(move || {
                                self.confirming.get() || self.selected.with(Vec::is_empty)
                            })
                            .on_press(move || self.search())
                            .into_element(),
                        ),
                        Page::Summary => Some(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Md,
                                tr("search.group.rerun"),
                            )
                            .on_press(move || self.search())
                            .into_element(),
                        ),
                        Page::Mailbox(id) => Some(self.paging(id)),
                        Page::Closed => None,
                    })),
            ))
    }
}
