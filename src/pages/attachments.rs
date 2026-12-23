//! A file-oriented view of mail. Pagination is by source message so a group
//! cannot be split at a page boundary, even when a search matches one file.
mod catalog;
mod model;

use std::rc::Rc;

use fluxmail_proto::{AttachmentFilter, Event, MessageId, PartId};
use nsh_core::prelude::*;

use self::{
    catalog::PAGE,
    model::{Display, Question, Selection},
};
use crate::{
    attachment_actions::AttachmentActions,
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, Tab, ensure_nav},
    store::{Store, use_store},
    ui::{
        self,
        attachments::{self as styled, Action, Cursor, Filters, Note, Place, Rows, Status},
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
    dirty: Signal<bool>,
    depth: Stored<u32>,
    request: Signal<(u64, bool)>,
    selecting: Signal<bool>,
    select_failed: Signal<bool>,
    /// Selected files a save did not find any more, as of a revision.
    gone: Signal<Option<(u64, Selection)>>,
    actions: AttachmentActions,
    cursor: Cursor,
    /// The row the preview was opened from, which gets the focus back.
    opened: Stored<Option<Place>>,
}

impl Center {
    fn load_results(self, more: bool) {
        self.dirty.set(false);
        self.request.update(|r| *r = (r.0.wrapping_add(1), more));
    }

    /// Changes which rows there are. If the row with the focus goes, or the
    /// one that waits for it behind the preview, its neighbour takes over.
    fn change_rows(self, change: impl FnOnce(&mut Display)) {
        let waiting = self.opened.get();
        let behind_preview = waiting.is_some();
        let held = waiting
            .or_else(|| self.cursor.held())
            .and_then(|place| Some((self.display.with_untracked(|d| d.position(&place))?, place)));
        self.display.update(change);
        self.cursor.release(|target| {
            self.display
                .with_untracked(|d| d.position(target).is_some())
        });
        let Some((index, place)) = held else { return };
        let neighbour = self.display.with_untracked(|d| {
            if d.position(&place).is_some() {
                return None;
            }
            // A file folded away leaves the focus to its letter.
            let letter = Place::Group(place.message());
            if d.position(&letter).is_some() {
                return Some(letter);
            }
            d.get(index.min(d.len().saturating_sub(1)))
                .map(|row| row.place())
        });
        let Some(neighbour) = neighbour else { return };
        if behind_preview {
            self.opened.replace(Some(neighbour));
        } else {
            self.cursor.focus(neighbour);
        }
    }

    fn preview(self, id: MessageId, part: PartId) {
        let files = self
            .display
            .with_untracked(|d| d.group(id).map(|g| (g.generation, Rc::clone(&g.files))));
        if let Some((generation, files)) = files
            && let Some(index) = files.iter().position(|a| a.part == part)
        {
            self.opened.replace(Some(Place::File(id, part)));
            self.actions.indexed(generation).preview(id, files, index);
        }
    }

    fn save(self, id: MessageId, part: Option<PartId>) {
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
        if part.is_none() {
            self.actions.save_indexed_batch(files, 0);
        } else if let Some((_, generation, file)) = files.pop() {
            self.actions.indexed(generation).save(id, file);
        }
    }

    fn handle(self, action: Action) {
        match action {
            Action::ToggleGroup(id) => {
                ui::unfold_rows();
                self.change_rows(|d| d.toggle(id));
            }
            Action::ToggleMore(id) => {
                self.selecting.set(false);
                ui::unfold_rows();
                let mut revealed = None;
                self.display.update(|d| revealed = d.expand(id));
                if let Some(part) = revealed {
                    self.cursor.focus(Place::File(id, part));
                }
            }
            Action::Original(id) => self.nav.open_attachment_message(id),
            Action::Preview(id, part) => self.preview(id, part),
            Action::Select(id, part) => {
                self.selecting.set(false);
                self.display.update(|d| d.select(id, part.as_ref()));
            }
            Action::SelectAll => {
                self.selecting.set(false);
                self.select_all();
            }
            Action::ClearSelection => {
                self.selecting.set(false);
                self.display
                    .update(|d| d.set_selection(Selection::default()));
            }
            Action::Save(id, part) => self.save(id, part),
            Action::SaveSelected => self.actions.save_gathered(self.gather()),
            Action::CancelSave => self.store.stop_attachment_batch(),
            Action::Reset => self.filters.set(Filters::default()),
            Action::Refresh => {
                self.selecting.set(false);
                self.select_failed.set(false);
                self.refresh.update(|n| *n = n.wrapping_add(1));
                self.load_results(false);
            }
            Action::LoadMore => self.load_results(true),
        }
    }
}

/// Whether `next` only types on in the search of `old`. Everything else a
/// person changes is answered at once.
fn typing(old: &Question, next: &Question) -> bool {
    old.0 == next.0
        && old.1.query != next.1.query
        && !next.1.query.trim().is_empty()
        && AttachmentFilter {
            query: next.1.query.clone(),
            ..old.1.clone()
        } == next.1
}

/// Whether the search leaves anything out.
fn narrowed(filter: &AttachmentFilter) -> bool {
    !filter.query.trim().is_empty()
        || filter.kind != styled::Kind::All
        || filter.sent.is_some()
        || filter.dates.is_some()
}

/// What stands in the list's place while it has no rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Blank {
    Waiting,
    Failed,
    NoMatch,
    Nothing,
}

fn blank(state: Blank, act: impl Fn(Action) + Copy + 'static) -> AnyElement {
    match state {
        Blank::Waiting => ui::loading_state("attachments.scanning").into_element(),
        Blank::Failed => {
            ui::retry_state("attachments.scan_failed", move || act(Action::Refresh)).into_element()
        }
        Blank::NoMatch | Blank::Nothing => {
            let narrowed = state == Blank::NoMatch;
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .child(ui::empty_state(
                    if narrowed {
                        "attachments.no_match"
                    } else {
                        "attachments.empty"
                    },
                    "attachments.scope",
                ))
                .when(narrowed, |v| {
                    v.child(
                        ui::button(ui::Variant::Outline, tr("attachments.reset"))
                            .on_press(move || act(Action::Reset)),
                    )
                })
                .into_element()
        }
    }
}

fn center(store: Store, nav: Nav) -> impl IntoElement {
    let filters = signal(Filters::default());
    let display = signal_with(Display::default(), SignalEquals::Never);
    let actions = AttachmentActions::new();
    let refresh = signal(0_u64);
    let search = element_ref();
    let cursor = Cursor::new(search);
    let center = Center {
        store,
        nav,
        display,
        filters,
        actions,
        refresh,
        cursor,
        unresolved: signal(0),
        dirty: signal(false),
        depth: stored(PAGE),
        request: signal((0, false)),
        selecting: signal(false),
        select_failed: signal(false),
        gone: signal_with(None, SignalEquals::Never),
        opened: stored(None),
    };
    // Include membership even in the unified view: account removal must
    // cancel both requests and clear all displayed names immediately.
    let scope = computed(move || (nav.attachment_account(store), store.account_ids()));
    let question = computed(move || {
        // A manual refresh can cross a local calendar boundary.
        refresh.with(|_| ());
        scope.with(|(account, accounts)| {
            (
                accounts.clone(),
                filters.with(|f| model::filter(*account, f)),
            )
        })
    });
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
    let asked = stored(0_u64);
    // An empty list means nothing before one whole scan is in it.
    let scanned = stored(false);
    let settled = signal(false);
    let scan = resource(
        move || Some((scope.get(), revision.get(), refresh.get())),
        move |(scope, _, refresh), _| {
            let account = scope.0;
            let retry = asked.replace(refresh) != refresh;
            if previous.with(|old| old.as_ref() != Some(&scope)) {
                previous.replace(Some(scope));
                center.unresolved.set(0);
                scanned.replace(false);
                settled.set(false);
            }
            async move {
                let result = center.scan(account, retry).await;
                scanned.replace(true);
                center.dirty.set(true);
                result
            }
        },
    );
    // Let a scan finish before catching up once to the newest source
    // revision. Index fills do not advance the source revision.
    effect(move || {
        if visible() && !scan.loading() {
            revision.set(store.attachment_revision());
        }
    });
    let prior = stored(None::<Question>);
    let results = resource(
        move || Some((question.get(), center.request.get())),
        move |(question, (_, more)), _| {
            let (changed, typing) = prior.with(|old| {
                (
                    old.as_ref() != Some(&question),
                    old.as_ref().is_some_and(|old| typing(old, &question)),
                )
            });
            if changed {
                prior.replace(Some(question.clone()));
                center.selecting.set(false);
                center.select_failed.set(false);
                center.depth.replace(PAGE);
                center.opened.replace(None);
                cursor.release(|_| false);
                actions.close();
                // Another account's mail must not linger, even dimmed.
                let foreign = display.with_untracked(|d| {
                    d.question.as_ref().is_some_and(|(accounts, filter)| {
                        *accounts != question.0 || filter.account != question.1.account
                    })
                });
                if foreign {
                    display.set(Display::default());
                }
            }
            async move {
                if typing {
                    timer(ui::TYPING_PAUSE).await;
                }
                let complete = scanned.get();
                let result = center.load(question, more && !changed).await;
                if complete {
                    settled.set(true);
                }
                result
            }
        },
    );
    effect(move || {
        if center.dirty.get() && !results.loading() {
            center.load_results(false);
        }
    });
    // The engine tells nobody about a part the app downloaded itself.
    let fetches = stored(untracked(move || store.attachment_fetches()));
    effect(move || {
        let now = store.attachment_fetches();
        if fetches.get() != now {
            fetches.replace(now);
            center.dirty.set(true);
        }
    });
    let _selecting = resource(
        move || center.selecting.get().then(|| question.get()),
        move |question, _| async move {
            let result = center.select_matches(question).await;
            center.select_failed.set(result.is_err());
            center.selecting.set(false);
            result
        },
    );
    effect(move || {
        center.gone.with(|gone| {
            if let Some((revision, gone)) = gone {
                display.update(|d| d.forget(*revision, gone));
            }
        });
    });
    let subscription = store.subscribe_events(move |event| {
        if let Event::MessagesRemoved { ids } = event {
            let previewed = center.opened.get().map(|place| place.message());
            center.change_rows(|d| d.remove(ids));
            if previewed.is_some_and(|id| ids.contains(&id)) {
                actions.close();
            }
            center.load_results(false);
        }
    });
    cleanup(move || store.unsubscribe_event(subscription));
    effect(move || {
        if actions.previewing() {
            return;
        }
        if let Some(place) = center.opened.with(Option::take)
            && untracked(visible)
        {
            cursor.focus(place);
        }
    });
    let stale = computed(move || {
        display.with(|d| {
            question.with(|asked| d.question.as_ref().is_some_and(|shown| shown != asked))
        })
    });
    let act = move |action| {
        let ignored = match action {
            Action::LoadMore => {
                results.loading()
                    || stale.get_untracked()
                    || results.with_error(|e| e.is_some())
                    || display.with_untracked(|d| d.next.is_none())
            }
            // The answer under way starts a selection of its own.
            Action::Select(..) | Action::SelectAll => stale.get_untracked(),
            _ => false,
        };
        if !ignored {
            center.handle(action);
        }
    };
    let count = computed(move || display.with(|d| d.total));
    let present = computed(move || display.with(|d| d.len() > 0));
    let unready = computed(move || {
        center.selecting.get() || stale.get() || display.with(|d| d.revision.is_none())
    });
    let status = Status {
        selected: computed(move || display.with(|d| d.choices.selection.count)),
        all: computed(move || display.with(Display::all)),
        unready,
        busy: computed(move || actions.saving_batch() || unready.get()),
        stale,
        present,
        batch: computed(move || store.attachment_batch()),
    };
    // Under an open dialog the page has no keys, and no row may take the
    // focus from it.
    let active = computed(move || visible() && !actions.previewing() && !nav.modal_owns_keyboard());
    cursor.bind(display, move || active.get(), act);
    effect(move || {
        if !active.get() {
            cursor.release(|_| false);
        }
    });
    let chosen = computed(move || status.selected.get() > 0);
    effect(move || {
        if active.get() && chosen.get() {
            on_key("escape", move |_| act(Action::ClearSelection));
        }
    });
    let loading = computed(move || scan.loading() || results.loading() || center.dirty.get());
    let failed = computed(move || {
        (scan.with_error(|e| e.is_some()) && !scan.loading())
            || (results.with_error(|e| e.is_some()) && !results.loading())
    });
    let nothing = computed(move || {
        if failed.get() {
            return Blank::Failed;
        }
        display.with(|d| match &d.question {
            Some(_) if !settled.get() => Blank::Waiting,
            Some((_, filter)) if narrowed(filter) => Blank::NoMatch,
            Some(_) => Blank::Nothing,
            None => Blank::Waiting,
        })
    });
    let note = computed(move || {
        let unavailable = center
            .unresolved
            .get()
            .saturating_add(display.with(|d| d.incomplete));
        if center.select_failed.get() {
            Note::Failed("attachments.selection_failed")
        } else if present.get() && failed.get() {
            Note::Failed("attachments.scan_failed")
        } else if present.get() && loading.get() {
            Note::Scanning
        } else if unavailable > 0 {
            Note::Incomplete(unavailable)
        } else if present.get() {
            Note::Scope
        } else {
            Note::Quiet
        }
    });
    let more = computed(move || display.with(|d| d.next.is_some()));
    styled::page()
        .test_id("attachment-center")
        .child(styled::toolbar(filters, count, act, search, cursor))
        .child(ensure_extensions().render_slot(SlotId::AttachmentToolbar))
        .child(ui::busy_edge(
            move || loading.get(),
            tr("attachments.scanning"),
        ))
        .child(when(
            move || present.get() || status.batch.with(Option::is_some),
            move || styled::columns(status, filters, cursor, act),
        ))
        .child(
            when(
                move || present.get(),
                move || {
                    styled::results(
                        display,
                        status,
                        cursor,
                        move |id, part| actions.busy(id, part),
                        act,
                    )
                },
            )
            .otherwise(move || {
                styled::subdued(stale).child(dynamic(move || blank(nothing.get(), act)))
            }),
        )
        .child(styled::footer(
            note,
            more,
            move || results.loading() || stale.get() || results.with_error(|e| e.is_some()),
            cursor,
            act,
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
