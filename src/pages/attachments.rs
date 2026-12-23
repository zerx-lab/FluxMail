//! A file-oriented view of mail. Pagination is by source message so a group
//! cannot be split at a page boundary, even when a search matches one file.
mod catalog;
mod model;

use std::rc::Rc;

use fluxmail_proto::{AccountId, AttachmentFilter, Event, MessageId};
use nsh_core::prelude::*;

use self::{
    catalog::{Bulk, PAGE},
    model::{Display, Selection},
};
use crate::{
    attachment_actions::AttachmentActions,
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, Tab, ensure_nav},
    store::{Store, use_store},
    ui::{
        self,
        attachments::{self as styled, Action, Filters, Rows},
    },
};

pub(crate) fn attachment_center() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::ATTACHMENTS, || {
        let store = use_store();
        let nav = ensure_nav();
        when(move || store.has_accounts(), move || center(store, nav)).otherwise(move || {
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .child(ui::empty_state("attachments.title", "attachments.connect"))
                .child(
                    ui::button(ui::Variant::Outline, tr("accounts.add"))
                        .on_press(move || nav.open_add_account(AddStep::Choose)),
                )
        })
    })
}

#[derive(Clone, Copy)]
struct Center {
    store: Store,
    nav: Nav,
    display: Signal<Display>,
    filters: Signal<Filters>,
    unresolved: Signal<u32>,
    refresh: Signal<u64>,
    cached_only: Stored<Vec<AccountId>>,
    dirty: Signal<bool>,
    depth: Stored<u32>,
    request: Signal<(u64, bool)>,
    bulk: Signal<Option<Bulk>>,
    bulk_failed: Signal<bool>,
    actions: AttachmentActions,
    previewing: Stored<Option<MessageId>>,
}

impl Center {
    fn load_results(self, more: bool) {
        self.dirty.set(false);
        self.request.update(|r| *r = (r.0.wrapping_add(1), more));
    }

    fn start_bulk(self, operation: Bulk) {
        self.bulk_failed.set(false);
        self.bulk.set(Some(operation));
    }

    fn handle(self, action: Action) {
        match action {
            Action::ToggleGroup(id) => self.display.update(|d| d.toggle(id)),
            Action::ToggleMore(id) => {
                if self.bulk.get_untracked() == Some(Bulk::Select) {
                    self.bulk.set(None);
                }
                self.display.update(|d| d.expand(id));
            }
            Action::Original(id) => self.nav.open_attachment_message(id),
            Action::Preview(id, part) => {
                let files = self
                    .display
                    .with_untracked(|d| d.group(id).map(|g| (g.generation, Rc::clone(&g.files))));
                if let Some((generation, files)) = files
                    && let Some(index) = files.iter().position(|a| a.part == part)
                {
                    self.previewing.replace(Some(id));
                    self.actions.indexed(generation).preview(id, files, index);
                }
            }
            Action::Select(id, part) => {
                self.bulk.set(None);
                self.display.update(|d| d.select(id, part.as_ref()));
            }
            Action::SelectAll => {
                self.bulk.set(None);
                self.select_all();
            }
            Action::ClearSelection => {
                self.bulk.set(None);
                self.display
                    .update(|d| d.set_selection(Selection::default()));
            }
            Action::Save(id, part) => {
                let Some(revision) = self.display.with_untracked(|d| d.revision) else {
                    return;
                };
                let mut files: Vec<_> = self.display.with_untracked(|d| {
                    let Some(group) = d.group(id) else {
                        return Vec::new();
                    };
                    group
                        .targets(d.choices.expanded(id))
                        .filter(|file| part.as_ref().is_none_or(|p| *p == file.part))
                        .map(|file| (id, group.generation, file.clone()))
                        .collect()
                });
                if part.is_some() {
                    if let Some((_, generation, file)) = files.pop() {
                        self.actions.indexed(generation).save(id, file);
                    }
                } else if !files.is_empty() {
                    self.actions.save_indexed_batch(files, revision);
                }
            }
            Action::SaveSelected => self.start_bulk(Bulk::Save),
            Action::Reset => self.filters.set(Filters::default()),
            Action::Refresh => {
                self.bulk.set(None);
                self.bulk_failed.set(false);
                self.cached_only.with(Vec::clear);
                self.refresh.update(|n| *n = n.wrapping_add(1));
                self.load_results(false);
            }
            Action::LoadMore => self.load_results(true),
        }
    }
}

fn center(store: Store, nav: Nav) -> impl IntoElement {
    let filters = signal(Filters::default());
    let display = signal_with(Display::default(), SignalEquals::Never);
    let actions = AttachmentActions::new();
    let refresh = signal(0_u64);
    let center = Center {
        store,
        nav,
        display,
        filters,
        actions,
        refresh,
        unresolved: signal(0),
        cached_only: stored(Vec::new()),
        dirty: signal(false),
        depth: stored(PAGE),
        request: signal((0, false)),
        bulk: signal(None),
        bulk_failed: signal(false),
        previewing: stored(None),
    };
    // Include membership even in the unified view: account removal must
    // cancel both requests and clear all displayed names immediately.
    let scope = computed(move || (nav.attachment_account(store), store.account_ids()));
    let filter = computed(move || {
        // A manual refresh can cross a local calendar boundary.
        refresh.with(|_| ());
        filters.with(|f| model::filter(scope.with(|s| s.0), f))
    });
    let search = element_ref();
    let visible = move || !nav.has_account_rail() || nav.active() == Tab::Attachments;
    if is_desktop() {
        effect(move || {
            if visible() {
                on_key("mod+f", move |_| search.focus());
            }
        });
    }
    let revision = signal(untracked(move || store.attachment_revision()));
    let previous = stored(None);
    let scan = resource(
        move || Some((scope.get(), revision.get(), refresh.get())),
        move |(scope, _, _), _| {
            let account = scope.0;
            if previous.with(|old| old.as_ref() != Some(&scope)) {
                previous.replace(Some(scope));
                center.unresolved.set(0);
                center.cached_only.with(Vec::clear);
            }
            center.scan(account)
        },
    );
    // Let a scan finish before catching up once to the newest source
    // revision. Index fills do not advance the source revision.
    effect(move || {
        if visible() && !scan.loading() {
            revision.set(store.attachment_revision());
        }
    });
    let prior = stored(None::<(Vec<AccountId>, AttachmentFilter)>);
    let results = resource(
        move || {
            Some((
                scope.with(|s| s.1.clone()),
                filter.get(),
                center.request.get(),
            ))
        },
        move |(accounts, filter, (_, more)), _| {
            let (changed, sort_only) = prior.with(|old| {
                let Some((ids, previous)) = old else {
                    return (true, false);
                };
                if *ids != accounts {
                    return (true, false);
                }
                if *previous == filter {
                    return (false, false);
                }
                previous.sort = filter.sort;
                (true, *previous == filter)
            });
            if changed {
                prior.replace(Some((accounts, filter.clone())));
                center.bulk.set(None);
                center.bulk_failed.set(false);
                center.depth.replace(PAGE);
                center.previewing.replace(None);
                actions.close();
                display.update(|d| {
                    let mut fresh = Display::default();
                    if sort_only {
                        fresh.choices = std::mem::take(&mut d.choices);
                    }
                    *d = fresh;
                });
            }
            center.load(filter, more && !changed)
        },
    );
    effect(move || {
        if center.dirty.get() && !results.loading() {
            center.load_results(false);
        }
    });
    let _bulk = resource(
        move || center.bulk.get().map(|op| (op, filter.get())),
        move |(op, filter), _| async move {
            let result = center.collect(filter, op).await;
            center.bulk_failed.set(result.is_err());
            center.bulk.set(None);
            result
        },
    );
    let subscription = store.subscribe_events(move |event| {
        if let Event::MessagesRemoved { ids } = event {
            if center.previewing.get().is_some_and(|id| ids.contains(&id)) {
                center.previewing.replace(None);
                actions.close();
            }
            center.bulk.set(None);
            display.update(|d| d.remove(ids));
            center.load_results(false);
        }
    });
    cleanup(move || store.unsubscribe_event(subscription));
    let act = move |action| {
        if matches!(action, Action::LoadMore)
            && (results.loading()
                || results.with_error(|e| e.is_some())
                || display.with_untracked(|d| d.next.is_none()))
        {
            return;
        }
        center.handle(action);
    };
    let count = computed(move || display.with(|d| d.total));
    let present = computed(move || display.with(|d| d.len() > 0));
    let selected = computed(move || display.with(|d| d.choices.selection.count));
    let all = computed(move || display.with(Display::all));
    let busy = computed(move || {
        actions.busy() || center.bulk.get().is_some() || display.with(|d| d.revision.is_none())
    });
    let loading = move || scan.loading() || results.loading() || center.dirty.get();
    let failed = move || {
        (scan.with_error(|e| e.is_some()) && !scan.loading())
            || (results.with_error(|e| e.is_some()) && !results.loading())
    };
    let unavailable = computed(move || {
        center
            .unresolved
            .get()
            .saturating_add(display.with(|d| d.incomplete))
    });
    view()
        .test_id("attachment-center")
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .child(styled::toolbar(filters, count, act, search))
        .child(ensure_extensions().render_slot(SlotId::AttachmentToolbar))
        .child(
            when(
                move || present.get(),
                move || styled::results(display, selected, all, busy, filters, act),
            )
            .otherwise(move || {
                dynamic(move || {
                    if loading() {
                        return ui::loading_state("attachments.scanning").into_element();
                    }
                    if failed() {
                        return ui::retry_state("attachments.scan_failed", move || {
                            act(Action::Refresh)
                        })
                        .into_element();
                    }
                    let filtered = filters.with(|f| {
                        !f.query.trim().is_empty()
                            || f.kind != styled::Kind::All
                            || f.direction != styled::Direction::All
                            || f.period != styled::Period::All
                    });
                    view()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(ui::empty_state(
                            if filtered {
                                "attachments.no_match"
                            } else {
                                "attachments.empty"
                            },
                            "attachments.scope",
                        ))
                        .when(filtered, |v| {
                            v.child(
                                ui::button(ui::Variant::Outline, tr("attachments.reset"))
                                    .on_press(move || act(Action::Reset)),
                            )
                        })
                        .into_element()
                })
            }),
        )
        .child(when(
            move || present.get() && failed(),
            move || ui::retry_state("attachments.scan_failed", move || act(Action::Refresh)),
        ))
        .child(when(
            move || center.bulk_failed.get(),
            move || ui::retry_state("attachments.selection_failed", move || act(Action::Refresh)),
        ))
        .child(when(
            move || present.get() || unavailable.get() > 0,
            move || {
                view()
                    .px_4()
                    .py_1()
                    .flex_row()
                    .items_center()
                    .child(
                        ui::caption(move || {
                            if loading() {
                                nsh_core::t!("attachments.scanning")
                            } else if unavailable.get() > 0 {
                                nsh_core::t!("attachments.incomplete", count = unavailable.get())
                            } else {
                                nsh_core::t!("attachments.scope")
                            }
                        })
                        .flex_1(),
                    )
                    .child(when(
                        move || display.with(|d| d.next.is_some()),
                        move || {
                            ui::sized_button(
                                ui::Variant::Ghost,
                                ui::ButtonSize::Sm,
                                tr("mail.load_more"),
                            )
                            .test_id("attachment-load-more")
                            .disabled(move || {
                                results.loading() || results.with_error(|e| e.is_some())
                            })
                            .on_press(move || act(Action::LoadMore))
                        },
                    ))
            },
        ))
        // Preview always offers the original siblings, but never offer a
        // whole-message export while a filter hides some of those files.
        .child(actions.modal(move |id, total| {
            display.with_untracked(|d| {
                d.group(id)
                    .is_some_and(|group| group.targets(d.choices.expanded(id)).count() == total)
            })
        }))
}
