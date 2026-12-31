//! Mail organizer. The current page is the selection boundary. Refreshes
//! reconcile selection by message id, never by a row's current position.

mod actions;
mod cleanup;
mod export;
mod handoff;
mod history;
mod invoices;
mod model;
mod monthly;
mod progress;
mod receipts;
mod schedule;
mod scope;
mod steps;
mod team;
mod triage;
mod views;

use super::MailList;
use crate::{
    i18n::tr,
    mail_security::format_file_size,
    nav::Nav,
    pages::records::{Kind, Records, end_of_day, step_back},
    store::{Message, Preferences, Store, use_preferences},
    ui::{self, ButtonSize, FilterTab, Icon, Variant},
};
use fluxmail_proto::{
    AccountId, AttachmentCache, MessageId, OrganizerCursor, OrganizerItem, OrganizerPage,
    OrganizerQuery, OrganizerView,
};
use model::{Filter, Section};
use nsh_core::prelude::*;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

const PAGE: u32 = 50;

/// Detail has its own query. Back returns to the exact list, including
/// a submitted search, unsent text, and the page being reviewed.
#[derive(Clone, PartialEq)]
struct ListDetail {
    view: OrganizerView,
    source: scope::Targets,
    draft: String,
    term: String,
    cursors: Vec<OrganizerCursor>,
    // The grouped page can include other accounts. None means the old
    // selection expired while reading this subscription.
    selection: Option<(scope::Targets, HashSet<MessageId>)>,
}

#[derive(Clone, Copy)]
struct Center {
    store: Store,
    nav: Nav,
    list: MailList,
    prefs: Preferences,
    records: Records,
    owner: Owner,
    open: Signal<Option<Section>>,
    section: Signal<Section>,
    filter: Signal<Filter>,
    account: Signal<Option<AccountId>>,
    group: Signal<Option<ListDetail>>,
    draft: Signal<String>,
    term: Signal<String>,
    month: Signal<Option<receipts::Month>>,
    monthly: Signal<Option<monthly::Request>>,
    history: Signal<Option<(AccountId, u64)>>,
    cursors: Signal<Vec<OrganizerCursor>>,
    page: Signal<Rc<OrganizerPage>>,
    /// The query and reload count that `page` answers.
    answered: Signal<Option<(OrganizerQuery, u32)>>,
    chosen: Signal<HashSet<MessageId>>,
    scheduling: Signal<Option<Rc<Vec<OrganizerItem>>>>,
    team: Signal<team::Values>,
    editing_team: Signal<Option<team::Mode>>,
    team_target: Signal<Option<team::Target>>,
    views_open: Signal<bool>,
    progress_open: Signal<bool>,
    view_source: Signal<Option<crate::store::task_views::MailboxKey>>,
    handoff: Signal<Option<handoff::Selection>>,
    triage: Signal<Option<Rc<triage::Review>>>,
    customizing: Signal<bool>,
    task_undo: Signal<Rc<Vec<schedule::Edit>>>,
    guard: scope::Guard,
    cache: Signal<Option<(Option<AccountId>, AttachmentCache)>>,
    feedback: Signal<HashMap<MessageId, (String, bool)>>,
    summary: Signal<String>,
    issue: Signal<Option<Message>>,
    busy: Signal<bool>,
    stop: Signal<bool>,
    reload: Signal<u32>,
    now: Signal<i64>,
    through: Signal<i64>,
}

impl Center {
    fn new(
        store: Store,
        nav: Nav,
        list: MailList,
        open: Signal<Option<Section>>,
        initial: Section,
    ) -> Self {
        let now = ui::now_seconds().unwrap_or_default();
        Self {
            store,
            nav,
            list,
            open,
            prefs: use_preferences(),
            records: Records::ensure(),
            owner: Owner::current(),
            section: signal(initial),
            filter: signal(initial.first()),
            account: signal(list.account.get_untracked()),
            group: signal(None),
            draft: signal(String::new()),
            term: signal(String::new()),
            month: signal(None),
            monthly: signal(None),
            history: signal(None),
            cursors: signal(Vec::new()),
            page: signal(Rc::new(OrganizerPage::default())),
            chosen: signal(HashSet::new()),
            scheduling: signal(None),
            team: signal(team::Values::default()),
            editing_team: signal(None),
            team_target: signal(None),
            views_open: signal(false),
            progress_open: signal(false),
            view_source: signal(None),
            handoff: signal(None),
            triage: signal(None),
            customizing: signal(false),
            task_undo: signal(Rc::new(Vec::new())),
            guard: scope::Guard::new(),
            cache: signal(None),
            answered: signal(None),
            feedback: signal(HashMap::new()),
            summary: signal(String::new()),
            issue: signal(None),
            busy: signal(false),
            stop: signal(false),
            reload: signal(0),
            now: signal(now),
            through: signal(end_of_day(now, &untracked(ui::local_zone)).unwrap_or(now)),
        }
    }

    fn query(self) -> OrganizerQuery {
        let view = self.group.with(|group| {
            group.as_ref().map_or_else(
                || self.filter.get().view(self.now.get(), self.through.get()),
                |detail| detail.view.clone(),
            )
        });
        OrganizerQuery {
            view: self.team.with(|values| values.filter(view)),
            account: self.account.get(),
            text: self.term.get(),
            dated: self.month.get().map(|month| month.range),
            after: self.cursors.with(|stack| stack.last().copied()),
            limit: PAGE,
        }
    }

    fn cache_for_selection(self) -> Option<AttachmentCache> {
        let account = self.account.get();
        self.cache
            .get()
            .filter(|(scope, _)| *scope == account)
            .map(|(_, value)| value)
    }

    fn grouped(self) -> bool {
        self.section.get() == Section::Subscriptions && self.group.with(Option::is_none)
    }

    fn reset_rows(self) {
        self.chosen.set(HashSet::new());
        self.page.set(Rc::new(OrganizerPage::default()));
        self.answered.set(None);
        self.issue.set(None);
        self.summary.set(String::new());
    }

    fn clear_filter(self) {
        self.view_source.set(None);
        self.team.set(team::Values::default());
        self.month.set(None);
        self.draft.set(String::new());
        self.term.set(String::new());
        self.cursors.set(Vec::new());
        self.reset_rows();
    }

    fn switch_account(self, id: Option<AccountId>) {
        if self.account.get_untracked() != id {
            self.task_undo.set(Rc::new(Vec::new()));
            self.guard.undo.set(scope::Targets::default());
            self.team.set(team::Values::default());
            if self.view_source.with_untracked(Option::is_some) {
                self.clear_filter();
                self.filter.set(Filter::Active);
            }
            self.account.set(id);
        }
    }

    fn show(self, section: Section) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.clear_filter();
            self.section.set(section);
            self.group.set(None);
            self.filter.set(section.first());
            self.refresh();
        });
    }

    /// A deadline cursor belongs to the actual cutoff used in the query.
    /// Recomputing *both* cutoffs in a new zone misses a travel-day change
    /// even if the device wakes at precisely the same instant.
    fn tick(self, now: i64, zone: &jiff::tz::TimeZone) {
        let through = end_of_day(now, zone).unwrap_or(now);
        batch(|| {
            if through != self.through.get_untracked() {
                if matches!(self.filter.get_untracked(), Filter::Today | Filter::Future) {
                    self.cursors.set(Vec::new());
                    self.reset_rows();
                }
                self.through.set(through);
            }
            if now != self.now.get_untracked() {
                self.now.set(now);
            }
        });
    }

    fn refresh(self) {
        batch(|| {
            if let Some(now) = ui::now_seconds() {
                self.tick(now, &untracked(ui::local_zone));
            }
            self.reload.update(|rev| *rev = rev.wrapping_add(1));
        });
    }

    fn search(self) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.cursors.set(Vec::new());
            self.term.set(self.draft.get_untracked().trim().to_owned());
            self.reset_rows();
            self.refresh();
        });
    }

    fn selected(self) -> Vec<OrganizerItem> {
        let grouped = self.grouped();
        self.page.with(|page| {
            self.chosen.with(|ids| {
                page.items
                    .iter()
                    .filter(|item| {
                        ids.contains(&item.message.id) && model::selectable(item, grouped)
                    })
                    .cloned()
                    .collect()
            })
        })
    }

    fn leave(self) {
        if self.busy.get_untracked() {
            self.stop.set(true);
        } else if let Some(detail) = self.group.get_untracked() {
            batch(|| {
                self.reset_rows();
                self.group.set(None);
                self.draft.set(detail.draft);
                self.term.set(detail.term);
                self.cursors.set(detail.cursors);
                if let Some((targets, ids)) = detail.selection
                    && targets.current(self.store)
                {
                    self.guard.selected.set(targets);
                    self.chosen.set(ids);
                } else {
                    self.issue.set(Some(scope::notice(self)));
                }
                self.refresh();
            });
        } else {
            self.open.set(None);
        }
    }

    fn original(self, id: MessageId) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.open.set(None);
            self.nav.open_attachment_message(id);
        });
    }

    fn activate(self, item: &OrganizerItem) {
        if self.busy.get_untracked() {
            return;
        }
        match self.section.get_untracked() {
            Section::Tasks => self.records.open(Kind::Task, &item.message),
            Section::Expenses => self.records.open(Kind::Expense, &item.message),
            Section::Subscriptions if self.group.get_untracked().is_none() => batch(|| {
                self.group.set(Some(ListDetail {
                    view: model::list_key(item),
                    source: scope::Targets::capture(self.store, [item.message.account]),
                    draft: self.draft.get_untracked(),
                    term: self.term.get_untracked(),
                    cursors: self.cursors.get_untracked(),
                    selection: Some((
                        self.guard.selected.get_untracked(),
                        self.chosen.get_untracked(),
                    )),
                }));
                self.clear_filter();
            }),
            _ => self.original(item.message.id),
        }
    }
}

pub(super) fn dialog(
    store: Store,
    nav: Nav,
    list: MailList,
    open: Signal<Option<Section>>,
) -> impl IntoElement {
    dynamic(move || {
        open.get().map(|initial| {
            untracked(|| {
                let center = Center::new(store, nav, list, open, initial);
                panel(center).into_element()
            })
        })
    })
}

fn panel(state: Center) -> impl IntoElement {
    let store = state.store;
    // Desktop panels can fill the available height too. Keep the footer
    // clear through nested forms, then restore pending sync notices.
    store.notifications().defer_sync();
    let busy = state.busy;
    scope::watch(state);
    // A restore or a delegated mailbox switch can keep the same numeric
    // account id. Never carry typed or saved criteria into the new mailbox.
    let outdated = computed(move || {
        state
            .team_target
            .with(|target| target.as_ref().is_some_and(|target| !target.current(store)))
            || state.view_source.with(|origin| {
                origin.as_ref().is_some_and(|key| {
                    state
                        .account
                        .get()
                        .and_then(|id| store.task_scope(id))
                        .as_ref()
                        != Some(key)
                })
            })
    });
    effect(move || {
        if outdated.get() {
            batch(|| {
                state.views_open.set(false);
                state.editing_team.set(None);
                state.team_target.set(None);
                state.scheduling.set(None);
                state.handoff.set(None);
                state.triage.set(None);
                state.task_undo.set(Rc::new(Vec::new()));
                state.guard.undo.set(scope::Targets::default());
                state.clear_filter();
                state.filter.set(Filter::Active);
                // The same numeric account and an already-empty search can
                // otherwise leave the resource key unchanged after reset.
                state.refresh();
                state.issue.set(Some(team::CHANGED));
            });
        }
    });
    // A long-open review must follow the local day, including a device
    // that slept through midnight. Hold the selection stable while editing.
    effect(move || {
        if state.section.get() != Section::Tasks
            || busy.get()
            || state.scheduling.with(Option::is_some)
            || state.editing_team.with(Option::is_some)
            || state.handoff.with(Option::is_some)
            || state.triage.with(Option::is_some)
        {
            return;
        }
        let _awake = (lifecycle(), wake_count());
        let zone = ui::local_zone();
        spawn(async move {
            while let Some(now) = ui::now_seconds() {
                state.tick(now, &zone);
                let rest = 60 - now.rem_euclid(60);
                timer(Duration::from_secs(rest.unsigned_abs())).await;
            }
        });
    });
    // The mail and file revisions the latest load read, and what asks for
    // another one.
    let started = stored(None::<(u64, Option<u64>)>);
    let again = signal(0_u64);
    let reader = resource(
        move || {
            if outdated.get() {
                return None;
            }
            again.with(|_| ());
            Some((state.query(), state.reload.get()))
        },
        move |(query, reload), _| async move {
            let storage = matches!(query.view, OrganizerView::Cleanup(_));
            let files = storage || matches!(query.view, OrganizerView::Expenses(_));
            started.replace(Some((
                store.mail_revision(),
                files.then(|| store.attachment_revision()),
            )));
            let question = (query.clone(), reload);
            let grouped = query.view.groups_subscriptions();
            let account = query.account;
            let page = store.organizer_page(query).await?;
            if step_back(state.cursors, &page, PAGE) {
                return Ok(());
            }
            let cache = if storage {
                Some((account, store.attachment_cache(account).await?))
            } else {
                None
            };
            batch(|| {
                state.cache.set(cache);
                state.chosen.update(|ids| {
                    ids.retain(|id| {
                        page.items
                            .iter()
                            .any(|row| row.message.id == *id && model::selectable(row, grouped))
                    })
                });
                state.page.set(Rc::new(page));
                state.answered.set(Some(question));
            });
            Ok::<(), Message>(())
        },
    );
    // A resource drops its running load for a new one, so mail that keeps
    // changing would never let a page finish. What changes during a load is
    // read by one more after it.
    effect(move || {
        let (mail, files) = (store.mail_revision(), store.attachment_revision());
        if !reader.loading()
            && started.get().is_some_and(|(read_mail, read_files)| {
                read_mail != mail || read_files.is_some_and(|read| read != files)
            })
        {
            again.update(|turn| *turn = turn.wrapping_add(1));
        }
    });
    // Reading the same question again leaves the rows and paging usable.
    let waiting = computed(move || {
        reader.loading()
            && state
                .answered
                .with(|answered| answered.as_ref() != Some(&(state.query(), state.reload.get())))
    });
    let disabled = move || busy.get() || waiting.get() || reader.error().is_some();
    // Keep the list mounted across a refresh. Rebuilding it on every
    // indexing update can steal a press, focus or the scroll position
    // even when the message ids are unchanged.
    let has_rows = computed(move || {
        reader.error().is_none() && !state.page.with(|page| page.items.is_empty())
    });
    let previous = move || {
        if disabled() {
            return;
        }
        batch(|| {
            state.cursors.update(|stack| {
                stack.pop();
            });
            state.reset_rows();
        });
    };
    let next = move || {
        if disabled() {
            return;
        }
        if let Some(after) = state.page.with_untracked(|page| page.next) {
            batch(|| {
                state.cursors.update(|stack| stack.push(after));
                state.reset_rows();
            });
        }
    };
    let filters = Section::ALL
        .into_iter()
        .map(|section| FilterTab {
            value: section,
            label: section.label(),
            count: None,
        })
        .collect();
    let close = move || state.leave();
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 660.0))),
        )
        .child(ui::dialog_header_with_disabled_close(
            tr("organizer.title"),
            move || busy.get(),
            close,
        ))
        .child(
            view()
                .px_4()
                .pt_3()
                .pb_2()
                .gap_2()
                // Keep room for two rows when the selection actions wrap.
                .style_when(ui::is_cramped, |s| s.pt_2().pb_1().gap_1())
                .child(ui::filter_bar(
                    filters,
                    ButtonSize::Sm,
                    move || state.section.get(),
                    move |section| state.show(section),
                ))
                .child(controls(state))
                .child(when(
                    move || state.section.get() == Section::Storage,
                    move || cache_bar(state),
                ))
                .child(when(
                    move || {
                        state.group.with(Option::is_none)
                            && (state.chosen.with(HashSet::is_empty)
                                || (!ui::is_cramped() && state.section.get() != Section::Expenses))
                    },
                    move || {
                        dynamic(move || {
                            if let Some(summary) = state.team.with(team::Values::summary) {
                                return ui::note(summary).truncate().into_element();
                            }
                            let text = move || {
                                if let Filter::Custom(limits) = state.filter.get() {
                                    return Some(limits.summary());
                                }
                                let key = match state.filter.get() {
                                    Filter::OpenSteps => "office.step_filter.open_hint",
                                    Filter::UnassignedSteps => "office.step_filter.unassigned_hint",
                                    Filter::Subscriptions(Some(
                                        fluxmail_proto::SubscriptionFilter::LaterMail,
                                    )) => "organizer.lists.later_hint",
                                    Filter::Subscriptions(Some(
                                        fluxmail_proto::SubscriptionFilter::Checkable,
                                    )) => "organizer.lists.check_hint",
                                    Filter::Subscriptions(Some(
                                        fluxmail_proto::SubscriptionFilter::Manual,
                                    )) => "organizer.lists.manual_hint",
                                    // The empty list says how to fill it; a
                                    // full one explains itself.
                                    _ if state.section.get() == Section::Tasks => return None,
                                    _ => state.section.get().hint(),
                                };
                                Some(nsh_core::t!(key))
                            };
                            when(
                                move || text().is_some(),
                                move || ui::note(move || text().unwrap_or_default()),
                            )
                            .into_element()
                        })
                    },
                ))
                .child(when(
                    move || {
                        state.section.get() == Section::Expenses
                            && !state.chosen.with(HashSet::is_empty)
                    },
                    move || receipts::summary(state),
                ))
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(when(
                            move || state.section.get() == Section::Expenses,
                            move || receipts::period(state),
                        ))
                        .child(
                            view().flex_1().min_w(px(120.0)).child(
                                ui::caption(move || {
                                    if waiting.get() {
                                        return nsh_core::t!("mail.loading");
                                    }
                                    state.page.with(|page| {
                                        let key = if page.messages == 1 {
                                            "organizer.totals_one"
                                        } else {
                                            "organizer.totals"
                                        };
                                        nsh_core::t!(
                                            key,
                                            count = page.messages,
                                            size = model::size(page.bytes, page.unknown_sizes),
                                            page = state.cursors.with(Vec::len) + 1
                                        )
                                    })
                                })
                                .truncate(),
                            ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(
                                    ui::icon_button(Icon::ChevronLeft, "organizer.previous")
                                        .disabled(move || {
                                            disabled() || state.cursors.with(Vec::is_empty)
                                        })
                                        .on_press(previous),
                                )
                                .child(
                                    ui::icon_button(Icon::ChevronRight, "organizer.next")
                                        .disabled(move || {
                                            disabled()
                                                || state.page.with(|page| page.next.is_none())
                                        })
                                        .on_press(next),
                                )
                                .child(
                                    ui::icon_button(Icon::Refresh, "organizer.refresh")
                                        .disabled(move || busy.get() || waiting.get())
                                        .on_press(move || state.refresh()),
                                ),
                        ),
                ),
        )
        .child(when(move || has_rows.get(), move || rows(state)))
        .child(dynamic(move || {
            if has_rows.get() {
                return None;
            }
            if let Some(error) = reader.error() {
                return Some(
                    view()
                        .flex_1()
                        .px_4()
                        .gap_2()
                        .child(ui::inline_error(move || error.text()))
                        .child(
                            ui::button(Variant::Outline, tr("common.retry"))
                                .on_press(move || state.refresh()),
                        )
                        .into_element(),
                );
            }
            Some(if waiting.get() {
                ui::loading_state("mail.loading").into_element()
            } else {
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .justify_center()
                    .px_5()
                    .gap_1()
                    .child(ui::note(tr("organizer.empty")))
                    .child(when(
                        move || state.section.get() == Section::Tasks,
                        || ui::note(tr("organizer.tasks.hint")),
                    ))
                    .into_element()
            })
        }))
        .child(dynamic(move || {
            state.issue.get().map(|issue| {
                view()
                    .px_4()
                    .py_1()
                    .child(ui::inline_error(move || issue.text()))
                    .into_element()
            })
        }))
        .child(when(
            move || state.summary.with(|s| !s.is_empty()) || schedule::can_undo(state),
            move || {
                view()
                    .px_4()
                    .py_1()
                    .flex_row()
                    .gap_2()
                    .items_center()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(ui::note(move || state.summary.get())),
                    )
                    .child(when(
                        move || schedule::can_undo(state),
                        move || schedule::undo_button(state),
                    ))
            },
        ))
        .child(schedule::dialog(state))
        .child(team::dialog(state))
        .child(views::dialog(state))
        .child(progress::dialog(state))
        .child(monthly::dialog(state))
        .child(history::dialog(state))
        .child(handoff::dialog(state))
        .child(triage::dialog(state))
        .child(cleanup::dialog(state))
        // A changed filter, account or page clears the rows synchronously.
        // A background refresh of the same page keeps its checkboxes and
        // actions usable. Cleanup and unsubscribe re-read before applying.
        .child(ui::dialog_footer(footer(state, move || {
            busy.get() || !has_rows.get()
        })));
    ui::modal(
        tr("organizer.title"),
        px(700.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn controls(state: Center) -> impl IntoElement {
    let account_label = move || {
        state.account.get().map_or_else(
            || nsh_core::t!("mail.all_accounts"),
            |id| state.store.folder_account_address(id),
        )
    };
    let accounts = state.store.accounts();
    let mut names = HashSet::new();
    let duplicates: HashSet<_> = accounts
        .iter()
        .filter_map(|account| {
            let name = account.label();
            (!names.insert(name)).then(|| name.to_owned())
        })
        .collect();
    let account = ui::menu(
        ui::menu_button(ButtonSize::Sm, account_label, tr("mail.smart.account")),
        false,
    )
    .child(
        ui::check_menu_item(
            tr("mail.all_accounts"),
            move || state.account.get().is_none(),
            move || set_account(state, None),
        )
        .disabled(state.busy),
    )
    .children(accounts.into_iter().map(move |account| {
        let id = account.id;
        let label = if duplicates.contains(account.label()) {
            account.address.to_string()
        } else {
            account.label().to_owned()
        };
        ui::check_menu_item(
            move || label.clone(),
            move || state.account.get() == Some(id),
            move || set_account(state, Some(id)),
        )
        .disabled(state.busy)
    }));
    let filter = dynamic(move || {
        let section = state.section.get();
        if state.group.with(Option::is_some) {
            return None;
        }
        Some(
            ui::menu(
                ui::menu_button(
                    ButtonSize::Sm,
                    move || nsh_core::t!(state.filter.get().label()),
                    tr("organizer.filter"),
                ),
                false,
            )
            .children(section.filters().into_iter().map(move |filter| {
                ui::check_menu_item(
                    tr(filter.label()),
                    move || {
                        state.filter.get() == filter
                            || matches!(
                                (state.filter.get(), filter),
                                (Filter::Custom(_), Filter::Custom(_))
                            )
                    },
                    move || {
                        if matches!(filter, Filter::Custom(_)) {
                            state.customizing.set(true);
                            return;
                        }
                        batch(|| {
                            if filter != Filter::OpenSteps {
                                state.team.update(|values| values.owner = None);
                            }
                            state.filter.set(filter);
                            state.search();
                        })
                    },
                )
                .disabled(state.busy)
            }))
            .into_element(),
        )
    });
    let draft = state.draft;
    let search = ui::search_field(
        "organizer.search",
        draft,
        move || !draft.with(String::is_empty) || !state.term.with(String::is_empty),
        move || state.search(),
        move || {
            draft.set(String::new());
            state.search();
        },
    );
    // Account and status filter, then the search with the tab's own buttons:
    // one line where they fit, two where they do not.
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w(px(0.0))
                .max_w(relative(1.0))
                .child(when(
                    move || state.group.with(Option::is_some),
                    move || {
                        ui::sized_icon_label_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            Icon::Back,
                            tr("organizer.subscriptions"),
                        )
                        .disabled(state.busy)
                        .on_press(move || state.leave())
                    },
                ))
                .child(
                    view()
                        .max_w(px(220.0))
                        .min_w(px(0.0))
                        .style_when(move || state.group.with(Option::is_some), |s| s.hidden())
                        .child(account),
                )
                .child(filter),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_grow(1.0)
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .child(
                    view()
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .basis(px(140.0))
                        .min_w(px(0.0))
                        // A phone keeps the buttons beside it.
                        .style_when(ui::is_compact, |s| s.basis(px(0.0)))
                        .child(search),
                )
                .child(when(
                    move || state.section.get() == Section::Tasks,
                    move || team::filter_button(state),
                ))
                .child(when(
                    move || state.section.get() == Section::Tasks,
                    move || views::button(state),
                ))
                .child(when(
                    move || state.section.get() == Section::Tasks,
                    move || progress::button(state),
                )),
        )
}

fn set_account(state: Center, id: Option<AccountId>) {
    if state.busy.get_untracked() {
        return;
    }
    batch(|| {
        state.switch_account(id);
        state.search();
    });
}

fn cache_bar(state: Center) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(view().flex_1().min_w(px(0.0)).child(ui::caption(move || {
            let Some(cache) = state.cache_for_selection() else {
                return nsh_core::t!("organizer.cache.scope.loading");
            };
            let clear = format_file_size(cache.evictable);
            let kept = format_file_size(cache.pinned);
            if let Some(account) = state.account.get() {
                nsh_core::t!(
                    "organizer.cache.scope.single",
                    address = state.store.folder_account_address(account),
                    clear = clear,
                    kept = kept
                )
            } else {
                nsh_core::t!("organizer.cache", clear = clear, kept = kept)
            }
        })))
        .child(
            ui::sized_button(
                Variant::Outline,
                ButtonSize::Sm,
                tr("organizer.cache.clear"),
            )
            .disabled(move || {
                state.busy.get()
                    || state
                        .cache_for_selection()
                        .is_none_or(|cache| cache.evictable == 0)
            })
            .on_press(move || actions::clear_cache(state)),
        )
}

fn rows(state: Center) -> impl IntoElement {
    nsh_core::element::list(
        move || state.page.with(|page| page.items.len()),
        move |at| {
            let row = computed(move || {
                state
                    .page
                    .with(|page| page.items.get(at.index()).cloned().map(Rc::new))
            });
            let title = move || {
                row.get()
                    .map(|item| model::title(&item, state.grouped()))
                    .unwrap_or_default()
            };
            let context = move || {
                row.get()
                    .map(|item| {
                        let account = state.store.folder_account_address(item.message.account);
                        let from = model::sender(&item);
                        let day = crate::pages::records::date_text(item.message.date);
                        let context = format!("{account} · {from} · {day}");
                        if state.section.get() == Section::Tasks
                            && let Some(project) = item
                                .record
                                .task
                                .as_ref()
                                .and_then(crate::pages::records::team::project)
                        {
                            if state.account.get().is_none() {
                                return format!("{account} · {project} · {from} · {day}");
                            }
                            return format!("{project} · {context}");
                        }
                        context
                    })
                    .unwrap_or_default()
            };
            let feedback = move || {
                row.get().and_then(|item| {
                    if !state.grouped() || item.unsubscribe_requested_at.is_some() {
                        return None;
                    }
                    state
                        .feedback
                        .with(|known| known.get(&item.message.id).cloned())
                })
            };
            let detail = move || {
                feedback()
                    .map(|(label, _)| label)
                    .or_else(|| {
                        row.get().map(|item| {
                            let text = state.answered.with(|snapshot| {
                                let view = snapshot.as_ref().map(|(query, _)| &query.view);
                                model::detail(state.section.get(), &item, state.grouped(), view)
                            });
                            if state.section.get() == Section::Tasks
                                && model::overdue(&item, state.now.get())
                            {
                                nsh_core::t!("organizer.overdue_row", detail = text)
                            } else {
                                text
                            }
                        })
                    })
                    .unwrap_or_default()
            };
            let problem = move || {
                feedback().is_some_and(|(_, problem)| problem)
                    || (state.section.get() == Section::Tasks
                        && row
                            .get()
                            .is_some_and(|item| model::overdue(&item, state.now.get())))
            };
            let selected = move || {
                row.get()
                    .is_some_and(|item| state.chosen.with(|ids| ids.contains(&item.message.id)))
            };
            let blocked = move || {
                state.busy.get()
                    || row
                        .get()
                        .is_none_or(|item| !model::selectable(&item, state.grouped()))
            };
            let toggle = move || {
                if untracked(blocked) {
                    return;
                }
                if let Some(item) = row.get_untracked() {
                    let id = item.message.id;
                    state.chosen.update(|ids| {
                        if !ids.remove(&id) {
                            ids.insert(id);
                        }
                    });
                }
            };
            let check = ui::selection_box(
                "organizer-select",
                move || nsh_core::t!("organizer.select", title = title()),
                selected,
                || false,
                toggle,
            )
            .disabled(blocked);
            let main = ui::organizer_row(title, context, detail, selected, problem)
                .disabled(state.busy)
                .on_press(move || {
                    if let Some(item) = row.get_untracked() {
                        state.activate(&item);
                    }
                });
            let action = when(
                move || {
                    state.grouped()
                        || matches!(state.section.get(), Section::Tasks | Section::Expenses)
                },
                move || {
                    ui::icon_button(Icon::Mail, "mail.reader.attachment_original")
                        .accessibility_label(move || {
                            Some(SharedString::from(nsh_core::t!(
                                "organizer.original",
                                title = title()
                            )))
                        })
                        .disabled(state.busy)
                        .on_press(move || {
                            if let Some(item) = row.get_untracked() {
                                state.original(item.message.id);
                            }
                        })
                },
            );
            view()
                .px_3()
                .py_0p5()
                .flex_row()
                .gap_1()
                .items_center()
                .child(check)
                .child(main)
                .child(action)
        },
    )
    .keys(move || {
        state.page.with(|page| {
            page.items
                .iter()
                .map(|item| item.message.id.get())
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(80.0))
    .test_id("organizer-rows")
    .flex_1()
    .min_h(px(0.0))
}

fn footer(state: Center, disabled: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
    let count = move || state.chosen.with(HashSet::len);
    let available = computed(move || {
        let grouped = state.grouped();
        state.page.with(|page| {
            page.items
                .iter()
                .filter(|item| model::selectable(item, grouped))
                .count()
        })
    });
    let all = move || count() > 0 && count() == available.get();
    let select = ui::selection_box(
        "organizer-page",
        tr("organizer.select_page"),
        all,
        move || count() > 0 && !all(),
        move || {
            if disabled() {
                return;
            }
            let ids = if all() {
                HashSet::new()
            } else {
                let grouped = untracked(|| state.grouped());
                state.page.with_untracked(|page| {
                    page.items
                        .iter()
                        .filter(|item| model::selectable(item, grouped))
                        .map(|i| i.message.id)
                        .collect()
                })
            };
            state.chosen.set(ids);
        },
    )
    .disabled(move || disabled() || available.get() == 0);
    // Every row in these views has open actions. A whole-task completion
    // would always be rejected. Offer the narrower action review instead.
    let actions_only = move || {
        state.section.get() == Section::Tasks
            && matches!(
                state.filter.get(),
                Filter::OpenSteps | Filter::UnassignedSteps
            )
    };
    let action = move || match state.section.get() {
        Section::Tasks if actions_only() => "office.triage.open",
        Section::Tasks if state.filter.get() == Filter::Done => "organizer.reopen",
        Section::Tasks if state.filter.get() == Filter::Deferred => "organizer.restore",
        Section::Tasks => "organizer.complete",
        Section::Subscriptions if state.grouped() => "organizer.unsubscribe",
        Section::Subscriptions => "mail.reader.mark_read",
        Section::Storage => "organizer.trash",
        Section::Expenses => export::label(),
    };
    let run = move || {
        if disabled() || count() == 0 {
            return;
        }
        if actions_only() {
            triage::open(state);
        } else {
            actions::run(state);
        }
    };
    view()
        .flex_row()
        .flex_1()
        .items_center()
        .flex_wrap()
        .gap_1()
        .child(select)
        .child(ui::caption(move || {
            if ui::is_cramped() {
                nsh_core::t!("organizer.selected_short", count = count())
            } else {
                nsh_core::t!("organizer.selected", count = count())
            }
        }))
        .child(view().flex_1())
        .child(when(
            move || {
                state.section.get() == Section::Tasks
                    && !matches!(state.filter.get(), Filter::Done | Filter::Deferred)
                    && count() > 0
            },
            move || schedule::button(state, disabled),
        ))
        .child(when(
            move || state.section.get() == Section::Tasks && count() > 0,
            move || team::batch_button(state, disabled),
        ))
        .child(when(
            move || {
                matches!(state.section.get(), Section::Tasks | Section::Expenses) && count() > 0
            },
            move || handoff::button(state, disabled),
        ))
        .child(when(
            move || state.section.get() == Section::Tasks && count() > 0,
            move || {
                ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(export::label()))
                    .disabled(disabled)
                    .on_press(move || actions::export_tasks(state))
            },
        ))
        .child(when(
            move || state.section.get() == Section::Expenses && count() > 0,
            move || receipts::status_menu(state, disabled),
        ))
        .child(when(
            move || state.busy.get() && state.grouped(),
            move || {
                ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("organizer.stop"))
                    .disabled(state.stop)
                    .on_press(move || state.stop.set(true))
            },
        ))
        .child(
            ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                nsh_core::t!(action())
            })
            .disabled(move || disabled() || count() == 0)
            .on_press(run),
        )
}
