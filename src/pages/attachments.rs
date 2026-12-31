//! A file-oriented view of mail. Pagination is by source message so a group
//! cannot be split at a page boundary, even when a search matches one file.
mod band;
mod catalog;
mod compare;
mod find;
mod model;
mod older;
mod presets;
mod retention;
mod versions;

use std::rc::Rc;
use std::time::Duration;

use fluxmail_proto::{AccountId, ArchivedId, AttachmentFilter, Command, Event, MessageId, PartId};
use nsh_core::element::{KeyOptions, on_key_with};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use self::{
    band::Band,
    catalog::{Holder, Opening, PAGE},
    model::{Display, Question, Selection, counterpart},
    older::Older,
};
use crate::{
    attachment_actions::AttachmentActions,
    attachment_transfer::{ImportTarget, Transfer},
    extensions::{self, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, Tab, ensure_nav},
    pages::records::{Kind as RecordKind, Records},
    store::{Store, attachment_filters::Scope as FilterScope, use_store},
    ui::{
        self,
        attachments::{
            self as styled, Action, Cursor, Filters, LookStep, Note, Place, Rows, Status,
        },
    },
};

pub(crate) fn attachment_center() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::ATTACHMENTS, || {
        let store = use_store();
        let nav = ensure_nav();
        when(
            move || store.has_accounts(),
            move || {
                center(
                    store,
                    nav,
                    computed(move || nav.attachment_account(store)),
                    None,
                )
            },
        )
        .otherwise(move || {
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

pub(super) fn picker(target: ImportTarget) -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let sender = target.sender.with(|s| s.account);
    let source = signal(Some(sender));
    let scope = computed(move || match source.get() {
        Some(id) if store.folder_support(id).is_none() => Some(sender),
        selected => selected,
    });
    let close = move || {
        let dismiss = target.close.with(|f| Rc::clone(f));
        dismiss();
    };
    effect(move || {
        if store.folder_support(sender).is_none() {
            store.report(
                "notifications.attachment",
                crate::store::Message::Label("compose.files.sender_missing"),
            );
            close();
        }
    });
    let title = tr("attachments.pick.title");
    ui::modal(
        title,
        px(920.0),
        ui::ModalPlacement::Adaptive,
        close,
        view()
            .test_id("attachment-picker")
            .h(px(680.0))
            .flex_shrink(1.0)
            .style_when(ui::is_compact, |v| v.flex_1())
            .child(ui::dialog_header(title, close))
            .child(
                ui::caption(move || {
                    nsh_core::t!(
                        "attachments.pick.sender",
                        address = target.sender.with(|s| s.address.clone())
                    )
                })
                .px_4()
                // With a pointer, the dialog title's inset.
                .when(is_desktop(), |v| v.px_5())
                .truncate(),
            )
            // The scope's own inset is 4pt short of it.
            .child(
                view()
                    .when(is_desktop(), |v| v.flex_row().px_1())
                    .child(super::attachment_scope(scope, move |id| source.set(id))),
            )
            .child(center(store, nav, scope, Some(target))),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Select,
    Send,
    Retain(bool),
}

/// What a person asks of a scan; one that catches up with the mailbox does
/// none of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// Ask again for what servers refused.
    Retry,
    /// That, and download the messages no server describes.
    Download,
    /// Download no more of them.
    Stop,
}

/// How long the page catches up with the mailbox before it says so, and how
/// long after the last time it stops saying so. The bodies of older mail come
/// in one by one, each with a scan of a moment: telling of every one would
/// make the indicators flash for minutes.
const CATCHING_UP: Duration = Duration::from_millis(600);

#[derive(Clone, Copy)]
struct Center {
    store: Store,
    nav: Nav,
    display: Signal<Display>,
    filters: Signal<Filters>,
    preset_scope: Memo<Option<FilterScope>>,
    preset_source: Signal<Option<FilterScope>>,
    /// Messages the last whole scan could not tell the files of.
    unresolved: Signal<u32>,
    /// How many messages a download has yet to deal with, while one runs.
    fetching: Signal<Option<u32>>,
    /// The last download left messages out.
    missed: Signal<bool>,
    /// Counts what was asked for by hand, with the last of it.
    refresh: Signal<(u64, Ask)>,
    /// A person waits for the work under way.
    awaited: Signal<bool>,
    dirty: Signal<bool>,
    depth: Stored<u32>,
    request: Signal<(u64, bool)>,
    pending: Signal<Option<Pending>>,
    select_failed: Signal<bool>,
    comparing: Signal<bool>,
    versions: Signal<bool>,
    finding: Signal<bool>,
    records: Records,
    /// Selected files a save did not find any more, as of a revision.
    gone: Signal<Option<(u64, Selection)>>,
    actions: AttachmentActions,
    cursor: Cursor,
    /// The row the preview was opened from, which gets the focus back.
    opened: Stored<Option<Place>>,
    /// Looks through mail that is only on the servers. The picker shows what
    /// they found, and starts none.
    older: Option<Older>,
    /// An archived message being stored, as its row names it. The list is
    /// not read again before its files are in its place.
    opening: Opening,
    transfer: Transfer,
    retention: retention::Retention,
    account: Memo<Option<AccountId>>,
    /// The page's: work a row or its menu starts ends with the page, not with
    /// them.
    owner: Owner,
}

impl Center {
    fn retry_bar(self, status: Status) -> impl IntoElement {
        let actions = self.actions;
        when(
            move || {
                is_desktop()
                    && !status.controls.picker
                    && !actions.saving_batch()
                    && actions.unsaved_count() > 0
            },
            move || {
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .px_4()
                    .py_1()
                    .gap_2()
                    .child(ui::caption(move || {
                        nsh_core::t!("attachments.retry.count", count = actions.unsaved_count())
                    }))
                    .child(
                        ui::sized_button(
                            ui::Variant::Outline,
                            ui::ButtonSize::Sm,
                            tr("attachments.retry.save"),
                        )
                        .test_id("attachment-retry-save")
                        .disabled(status.busy)
                        .on_press(move || self.retry_save()),
                    )
                    .child(
                        ui::icon_button(ui::Icon::Close, "attachments.retry.dismiss")
                            .test_id("attachment-dismiss-retry")
                            .on_press(move || actions.dismiss_unsaved()),
                    )
            },
        )
    }

    fn load_results(self, more: bool) {
        batch(|| {
            self.dirty.set(false);
            self.request.update(|r| *r = (r.0.wrapping_add(1), more));
        });
    }

    fn ask(self, ask: Ask) {
        self.select_failed.set(false);
        self.refresh
            .update(|(turn, last)| (*turn, *last) = (turn.wrapping_add(1), ask));
        // Only now there is work under way to wait for.
        self.awaited.set(ask != Ask::Stop);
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

    /// Stores the message of an archived row, then does `wanted` with it.
    fn fetch(self, id: ArchivedId, wanted: Action) {
        let old = id.stand_in();
        if !untracked(|| self.opening.idle()) {
            return;
        }
        let Some((files, targets)) = self.display.with_untracked(|d| {
            let group = d.group(old)?;
            let targets: Vec<_> = group
                .targets(d.choices.expanded(old))
                .map(|file| file.part.clone())
                .collect();
            Some((Rc::clone(&group.files), targets))
        }) else {
            return;
        };
        let holder = Holder::fresh();
        self.opening.hold(holder, old);
        let question = self.display.with_untracked(|d| d.question.clone());
        let work = async move {
            let opened = self.store.open_archived(id).await;
            let report = |message| self.store.report("notifications.attachment", message);
            let hit = match opened {
                Ok(Some(hit)) => hit,
                Ok(None) => {
                    report(crate::store::Message::Label("attachments.older.gone"));
                    self.change_rows(|d| d.remove(&[old]));
                    self.opening.release(holder);
                    self.dirty.set(true);
                    return;
                }
                Err(_) => {
                    report(crate::store::Message::MailOperation);
                    self.opening.release(holder);
                    return;
                }
            };
            let (new, generation) = (hit.group.message.id, hit.generation);
            let stored: Rc<[_]> = hit.group.attachments.clone().into();
            self.change_rows(|d| d.adopt(old, hit));
            self.opening.release(holder);
            self.dirty.set(true);
            // Nothing opens over a search the person has since changed.
            if matches!(
                wanted,
                Action::Original(_)
                    | Action::Preview(..)
                    | Action::TrackTask
                    | Action::TrackExpense
            ) && self.display.with_untracked(|d| d.question != question)
            {
                return;
            }
            let find = |part: &PartId| {
                let index = files.iter().position(|file| file.part == *part)?;
                counterpart(&files, index, &stored)
            };
            let actions = self.actions.indexed(generation);
            match wanted {
                Action::Original(_) => self.nav.open_attachment_message(new),
                Action::TrackTask | Action::TrackExpense => {
                    if self.display.with_untracked(Display::letter) == Some(new) {
                        self.handle(wanted);
                    }
                }
                Action::Preview(_, part) => match find(&part) {
                    Some(index) => {
                        let place = stored
                            .get(index)
                            .map(|file| Place::File(new, file.part.clone()));
                        self.opened.replace(place);
                        actions.preview(new, stored, index);
                    }
                    None => report(crate::store::Message::MailOperation),
                },
                Action::Save(_, Some(part)) => {
                    match find(&part).and_then(|index| stored.get(index)) {
                        Some(file) => actions.save(new, file.clone()),
                        None => report(crate::store::Message::MailOperation),
                    }
                }
                Action::Save(_, None) => {
                    let found: Vec<_> = targets
                        .iter()
                        .filter_map(|part| stored.get(find(part)?))
                        .map(|file| (new, generation, file.clone()))
                        .collect();
                    let missing = targets.len() - found.len();
                    self.actions.save_indexed_batch(found, missing);
                }
                _ => {}
            }
        };
        self.owner.run(|| spawn(work));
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
        if let Action::Original(id) | Action::Preview(id, _) | Action::Save(id, _) = &action
            && let Some(id) = ArchivedId::of(*id)
        {
            self.fetch(id, action);
            return;
        }
        match action {
            Action::ToggleGroup(id) => {
                ui::unfold_rows();
                self.change_rows(|d| d.toggle(id));
            }
            Action::ToggleMore(id) => {
                self.pending.set(None);
                ui::unfold_rows();
                let mut revealed = None;
                self.display.update(|d| revealed = d.expand(id));
                if let Some(part) = revealed {
                    self.cursor.focus(Place::File(id, part));
                }
            }
            Action::Original(id) => self.nav.open_attachment_message(id),
            Action::CompareSelected => self.comparing.set(true),
            Action::CompareVersions => self.versions.set(true),
            Action::FindInSelected => self.finding.set(true),
            Action::TrackExpense | Action::TrackTask => {
                let kind = if matches!(action, Action::TrackExpense) {
                    RecordKind::Expense
                } else {
                    RecordKind::Task
                };
                if let Some(id) = self
                    .display
                    .with_untracked(|d| d.choices.selection.one_message())
                {
                    if let Some(old) = ArchivedId::of(id) {
                        self.fetch(old, action);
                        return;
                    }
                    let owner = self.owner;
                    self.store.run_operation(async move {
                        let result = self.store.message_summary(id).await;
                        if !owner.is_live()
                            || self
                                .display
                                .with_untracked(|d| d.choices.selection.one_message())
                                != Some(id)
                        {
                            return;
                        }
                        match result {
                            Ok(message) => self.records.open(kind, &message),
                            Err(error) => self.store.report("notifications.attachment", error),
                        }
                    });
                }
            }
            Action::Preview(id, part) => self.preview(id, part),
            Action::Select(id, part) => {
                self.pending.set(None);
                self.display.update(|d| d.select(id, part.as_ref()));
            }
            Action::SelectOnly(place) => {
                self.pending.set(None);
                self.display.update(|d| d.select_only(place));
            }
            Action::Extend { from, to, additive } => {
                self.pending.set(None);
                self.display.update(|d| d.extend(from, &to, additive));
            }
            Action::SelectAll => {
                self.pending.set(None);
                self.select_all();
            }
            Action::ClearSelection => {
                self.pending.set(None);
                // The next range still starts where the cursor is.
                let anchor = self.cursor.last();
                self.display.update(|d| {
                    d.choices.anchor = anchor;
                    d.set_selection(Selection::default());
                });
            }
            Action::Save(id, part) => self.save(id, part),
            // Runs on past the page, and only the engine's end drops it.
            Action::SaveSelected => self.actions.save_gathered(self.gather(Holder::fresh())),
            Action::CancelSave => self.store.stop_attachment_batch(),
            Action::SendSelected => self.pending.set(Some(Pending::Send)),
            Action::RetainSelected => self.pending.set(Some(Pending::Retain(true))),
            Action::ReleaseSelected => self.pending.set(Some(Pending::Retain(false))),
            Action::ClearHistory => {
                let account = self.account.get_untracked();
                let scope = account.map_or_else(
                    || nsh_core::t!("mail.all_accounts"),
                    |id| self.store.folder_account_address(id),
                );
                self.store.run_operation(async move {
                    let result = ui::confirm_destructive_text(
                        nsh_core::t!("attachments.history.title", scope = scope),
                        nsh_core::t!("attachments.history.detail"),
                        "common.clear",
                    )
                    .await;
                    match result {
                        Ok(true) => {
                            if self
                                .store
                                .send_raw(Command::ClearAttachmentHistory { account })
                                .await
                                .is_err()
                            {
                                self.store.report(
                                    "notifications.attachment",
                                    crate::store::Message::MailOperation,
                                );
                            }
                        }
                        Err(error) => self.store.report("notifications.attachment", error),
                        Ok(false) => {}
                    }
                });
            }
            Action::Reset => self.filters.set(Filters::default()),
            Action::Refresh => {
                self.pending.set(None);
                self.ask(Ask::Retry);
                self.load_results(false);
            }
            Action::FetchMissing => self.ask(Ask::Download),
            Action::StopFetching => self.ask(Ask::Stop),
            Action::Look(step) => {
                if let Some(older) = self.older {
                    match step {
                        LookStep::Start | LookStep::Resume => older.start(),
                        LookStep::Stop => older.stop(),
                        LookStep::Clear => older.clear(),
                    }
                }
            }
            Action::LoadMore => self.load_results(true),
        }
    }
}

/// Whether the search leaves anything out.
fn narrowed(filter: &AttachmentFilter) -> bool {
    !filter.query.trim().is_empty()
        || filter.kind != styled::Kind::All
        || filter.sent.is_some()
        || filter.dates.is_some()
        || filter.extension.is_some()
        || filter.min_size.is_some()
        || filter.max_size.is_some()
        || filter.from.is_some()
        || filter.to.is_some()
        || filter.local_only
}

/// What stands in the list's place while it has no rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Blank {
    Invalid,
    History,
    Waiting,
    Failed,
    NoMatch,
    Nothing,
}

fn blank(state: Blank, act: impl Fn(Action) + Copy + 'static) -> AnyElement {
    match state {
        // The advanced filter editor already explains the malformed term.
        Blank::Invalid => view().into_element(),
        Blank::Waiting => ui::loading_state("attachments.scanning").into_element(),
        Blank::Failed => {
            ui::retry_state("attachments.scan_failed", move || act(Action::Refresh)).into_element()
        }
        Blank::NoMatch | Blank::Nothing | Blank::History => {
            let narrowed = state != Blank::Nothing;
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .child(ui::empty_state(
                    if state == Blank::History {
                        "attachments.history.empty"
                    } else if narrowed {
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

fn center(
    store: Store,
    nav: Nav,
    account: Memo<Option<AccountId>>,
    target: Option<ImportTarget>,
) -> impl IntoElement {
    let picker = target.is_some();
    // Choosing the same saved period after midnight must resolve it again.
    let filters = signal_with(Filters::default(), SignalEquals::Never);
    let advanced_open = signal(false);
    let presets_open = signal(false);
    let preset_scope = computed(move || store.attachment_filter_scope(account.get()));
    let preset_source = signal(None::<FilterScope>);
    let wrong_scope = computed(move || {
        preset_source.with(|origin| origin.is_some() && preset_scope.with(|now| now != origin))
    });
    let display = signal_with(Display::default(), SignalEquals::Never);
    let actions = AttachmentActions::new();
    let refresh = signal((0_u64, Ask::Retry));
    let search = element_ref();
    let cursor = Cursor::new(search);
    let older = (!picker).then(|| Older::new(store, account));
    let center = Center {
        store,
        nav,
        display,
        filters,
        preset_scope,
        preset_source,
        actions,
        transfer: Transfer::new(target),
        retention: retention::Retention::new(store, display),
        account,
        refresh,
        cursor,
        unresolved: signal(0),
        fetching: signal(None),
        missed: signal(false),
        awaited: signal(false),
        dirty: signal(false),
        depth: stored(PAGE),
        request: signal((0, false)),
        pending: signal(None),
        select_failed: signal(false),
        comparing: signal(false),
        versions: signal(false),
        finding: signal(false),
        records: Records::ensure(),
        gone: signal_with(None, SignalEquals::Never),
        opened: stored(None),
        older,
        opening: Opening::new(),
        owner: Owner::current(),
    };
    // Include membership even in the unified view: account removal must
    // cancel both requests and clear all displayed names immediately.
    let scope = computed(move || {
        let selected = account.get();
        let members = selected
            .map_or_else(|| store.account_ids(), |id| vec![id])
            .into_iter()
            .map(|id| (id, store.sender_epoch(id)))
            .collect::<model::Mailboxes>();
        (selected, members)
    });
    // Manual searches can be compared across accounts. A saved set of
    // terms (also while editing it) belongs to just the chosen scope.
    effect(move || {
        if wrong_scope.get() {
            batch(|| {
                advanced_open.set(false);
                presets_open.set(false);
                filters.set(Filters::default());
                preset_source.set(None);
                display.set(Display::default());
                center.pending.set(None);
                center.transfer.cancel();
                center.retention.dismiss();
            });
        } else if preset_source.with(Option::is_some) && filters.with(|f| *f == Filters::default())
        {
            preset_source.set(None);
        }
    });
    let question = computed(move || {
        if wrong_scope.get() {
            return Err("attachment_preset.changed");
        }
        // A manual refresh can cross a local calendar boundary.
        refresh.with(|_| ());
        scope.with(|(account, accounts)| {
            filters
                .with(|f| styled::resolve(*account, f))
                .map(|filter| (accounts.clone(), filter))
        })
    });
    let visible = move || picker || !nav.has_account_rail() || nav.active() == Tab::Attachments;
    // A source or period menu of the toolbar, while it shows.
    let choosing = signal(false);
    effect(move || {
        if !visible() {
            presets_open.set(false);
            center.finding.set(false);
            center.comparing.set(false);
            center.versions.set(false);
        }
    });
    let active = computed(move || {
        visible()
            && !advanced_open.get()
            && !presets_open.get()
            && !center.comparing.get()
            && !center.versions.get()
            && !center.finding.get()
            && !choosing.get()
            && !actions.previewing()
            // A row's menu has the keys while it shows.
            && !cursor.menu_open()
            && !center.transfer.busy()
            && !center.retention.blocks()
            && if picker {
                // The picker belongs to the composer, itself a modal on phones.
                !nav.palette_open()
            } else {
                !nav.modal_owns_keyboard() && store.notifications().open_dialogs() == 0
            }
    });
    if is_desktop() {
        effect(move || {
            if active.get() {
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
        move |(scope, _, (turn, ask)), _| {
            let account = scope.0;
            let ask = (asked.replace(turn) != turn).then_some(ask);
            if ask.is_some() {
                center.missed.set(false);
            }
            if previous.with(|old| old.as_ref() != Some(&scope)) {
                // Adding an account can expand the list without invalidating
                // an ongoing transfer. Switching or losing its scope cannot.
                previous.with(|old| {
                    if let Some((selected, members)) = old {
                        if *selected != account || model::replaced(members, &scope.1) {
                            center.retention.dismiss();
                        }
                        // An existing transfer checks mailbox epochs per file,
                        // so a change in one mailbox can spare unrelated files.
                        if *selected != account
                            || members.keys().any(|id| !scope.1.contains_key(id))
                        {
                            center.transfer.cancel();
                        }
                    }
                });
                previous.replace(Some(scope));
                center.unresolved.set(0);
                center.missed.set(false);
                scanned.replace(false);
                settled.set(false);
            }
            // A new scan ends the download of the one it takes the place of.
            center.fetching.set(
                (ask == Some(Ask::Download)).then(|| center.unresolved.get_untracked().max(1)),
            );
            async move {
                let result = center.scan(account, ask).await;
                scanned.replace(true);
                batch(|| {
                    center.fetching.set(None);
                    center.dirty.set(true);
                });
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
    let typed = stored(String::new());
    let results = resource(
        // The scope too: with a search term unfinished there is no question
        // that would change with it.
        move || Some((question.get().ok(), scope.get(), center.request.get())),
        move |(question, (account, ids), (_, more)), _| {
            // Another account's mail must not linger, even dimmed.
            let foreign = display.with_untracked(|d| {
                d.question.as_ref().is_some_and(|(accounts, filter)| {
                    model::replaced(accounts, &ids) || filter.account != account
                })
            });
            let changed = foreign || prior.with(|old| *old != question);
            // The text as written, terms like `from:` included. Everything
            // else a person changes is answered at once.
            let text = filters.with_untracked(|f| f.query.clone());
            let typing = changed && !text.trim().is_empty() && typed.with(|old| *old != text);
            typed.replace(text);
            if changed {
                prior.replace(question.clone());
                center.comparing.set(false);
                center.versions.set(false);
                center.finding.set(false);
                center.pending.set(None);
                center.select_failed.set(false);
                center.depth.replace(PAGE);
                center.opened.replace(None);
                cursor.release(|_| false);
                actions.close();
                actions.dismiss_unsaved();
                // A search still being typed leaves the rows alone; filters
                // that contradict each other have none.
                if foreign || question.is_none() && !typing {
                    display.set(Display::default());
                }
            }
            async move {
                let Some(question) = question else {
                    return Ok(());
                };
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
        if center.dirty.get()
            && !results.loading()
            && !center.retention.busy()
            && center.opening.idle()
        {
            center.load_results(false);
        }
    });
    if let Some(older) = older {
        let grown = computed(move || older.grown());
        let shown = stored(grown.get_untracked());
        effect(move || {
            let grown = grown.get();
            if shown.replace(grown) != grown {
                center.dirty.set(true);
            }
        });
    }
    // The task may finish after the initiating page has gone. Every open
    // catalog observes the same revision, including cross-account evictions.
    let last = stored(untracked(move || store.attachment_results_revision()));
    // The picker saves no files: a batch of the page behind it is not its own.
    let saving = move || !picker && actions.saving_batch();
    effect(move || {
        // Observe the latest revision once at the end of a batch. This does
        // not stall explicit searches or an unrelated source scan.
        if !visible() || saving() || center.transfer.busy() || center.retention.busy() {
            return;
        }
        let now = store.attachment_results_revision();
        if last.replace(now) != now {
            center.dirty.set(true);
        }
    });
    let _pending = resource(
        move || Some((center.pending.get()?, question.get().ok()?)),
        move |(operation, question), _| {
            // Another operation, or the page's end, drops a gathering under way.
            let holder = Holder::fresh();
            cleanup(move || center.opening.release(holder));
            async move {
                center.select_failed.set(false);
                let result = match operation {
                    Pending::Select => center.select_matches(question).await,
                    Pending::Send | Pending::Retain(_) => {
                        // Unlike saving, never send or retain a partial selection
                        // without letting the user confirm the surviving files.
                        match center.gather(holder).await {
                            Some((files, 0))
                                if !files.is_empty()
                                    && display.with_untracked(|d| {
                                        d.question.as_ref() == Some(&question)
                                    })
                                    && question
                                        .0
                                        .iter()
                                        .all(|(&id, &epoch)| store.sender_epoch(id) == epoch) =>
                            {
                                if let Pending::Retain(keep) = operation {
                                    center.retention.start(files, keep);
                                } else {
                                    center.transfer.start(files);
                                }
                                Ok(())
                            }
                            _ => Err(()),
                        }
                    }
                };
                center.select_failed.set(result.is_err());
                center.pending.set(None);
                result
            }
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
            // The row that will get focus may already be a neighbour.
            let previewed = actions.preview_message();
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
            d.question
                .as_ref()
                .is_some_and(|shown| question.with(|asked| asked.as_ref().ok() != Some(shown)))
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
            Action::Select(..)
            | Action::SelectOnly(..)
            | Action::Extend { .. }
            | Action::SelectAll => stale.get_untracked(),
            // Keeping files offline holds the list's saves until it ends.
            Action::Save(..) | Action::SaveSelected => untracked(|| center.retention.busy()),
            _ => false,
        };
        if !ignored {
            center.handle(action);
        }
    };
    let pointer = is_desktop().then(|| ui::PointerSelection::new(Band::new(center, stale, picker)));
    // What the band in progress would select. The selection itself, and the
    // bar that counts it, change once it is let go.
    let banded =
        computed(move || pointer?.preview_with(|places| display.with(|d| d.banded(places))));
    let preview = move |index| {
        banded.with(|selection| {
            let selection = selection.as_ref()?;
            display.with(|d| d.marks(index, selection))
        })
    };
    let count = computed(move || display.with(|d| d.total));
    let present = computed(move || display.with(|d| d.len() > 0));
    let unready = computed(move || {
        center.pending.get().is_some() || stale.get() || display.with(|d| d.revision.is_none())
    });
    let selecting = if picker || is_desktop() {
        signal(picker)
    } else {
        nav.attachment_selecting
    };
    let controls = styled::Controls {
        picker,
        selecting,
        selected_bytes: computed(move || display.with(Display::selected_bytes)),
        retained: computed(move || display.with(Display::all_retained)),
    };
    effect(move || {
        if !selecting.get() {
            center.handle(Action::ClearSelection);
        }
    });
    let operating = computed(move || saving() || center.transfer.busy() || center.retention.busy());
    let status = Status {
        controls,
        selected: computed(move || display.with(|d| d.choices.selection.count)),
        single_message: computed(move || {
            display.with(|d| d.choices.selection.one_message().is_some())
        }),
        all: computed(move || display.with(Display::all)),
        letter: computed(move || display.with(Display::letter)),
        unready,
        busy: computed(move || operating.get() || unready.get()),
        holding: computed(move || center.retention.busy()),
        stale,
        present,
        batch: computed(move || (!picker).then(|| store.attachment_batch()).flatten()),
    };
    // Under an open dialog the page has no keys, and no row may take the
    // focus from it.
    cursor.bind(display, !picker, stale, move || active.get(), act);
    effect(move || {
        if !active.get() {
            cursor.release(|_| false);
            // A touch can leave the search focused. Its Escape binding
            // would clear the query behind the dialog instead of closing it.
            if !is_desktop() {
                search.blur();
            }
        }
    });
    let chosen = computed(move || status.selected.get() > 0);
    effect(move || {
        if picker || !active.get() {
            return;
        }
        if chosen.get() {
            on_key("escape", move |_| act(Action::ClearSelection));
        }
        if is_desktop() {
            let options = KeyOptions {
                when: When::NotEditing,
                ..Default::default()
            };
            on_key_with("mod+a", options, move |_| {
                // Selecting all a second time would clear it.
                if !status.all.get_untracked() {
                    act(Action::SelectAll);
                }
            });
        }
    });
    let look = computed(move || older.and_then(Older::look));
    let more = computed(move || display.with(|d| d.next.is_some()));
    let loading_more = computed(move || {
        results.loading() && !stale.get() && center.request.with(|(_, more)| *more)
    });
    let working = computed(move || scan.loading() || results.loading() || center.dirty.get());
    effect(move || {
        if !working.get() {
            center.awaited.set(false);
        }
    });
    let lasting = signal(false);
    effect(move || {
        let working = working.get();
        if working != lasting.get_untracked() {
            // Dropped when that changes first.
            spawn(async move {
                timer(CATCHING_UP).await;
                lasting.set(working);
            });
        }
    });
    // What a person waits for shows at once, the rest once it takes time.
    let loading = computed(move || {
        let awaited = center.awaited.get() || !settled.get() || stale.get() || loading_more.get();
        lasting.get() || working.get() && awaited
    });
    let failed = computed(move || {
        (scan.with_error(|e| e.is_some()) && !scan.loading())
            || (results.with_error(|e| e.is_some()) && !results.loading())
    });
    let nothing = computed(move || {
        if question.with(Result::is_err) {
            return Blank::Invalid;
        }
        if failed.get() {
            return Blank::Failed;
        }
        display.with(|d| match &d.question {
            Some(_) if !settled.get() => Blank::Waiting,
            Some((_, filter)) if filter.recent => Blank::History,
            Some((_, filter)) if narrowed(filter) => Blank::NoMatch,
            Some(_) => Blank::Nothing,
            None => Blank::Waiting,
        })
    });
    let note = computed(move || {
        let unresolved = center.unresolved.get();
        let unavailable = unresolved.saturating_add(display.with(|d| d.incomplete));
        if center.select_failed.get() {
            Note::Failed("attachments.selection_failed")
        } else if present.get() && failed.get() {
            Note::Failed("attachments.scan_failed")
        } else if let Some(left) = center.fetching.get() {
            Note::Fetching(left)
        } else if present.get() && loading.get() {
            Note::Scanning
        } else if unresolved > 0 && center.missed.get() {
            Note::Missed(unresolved)
        } else if unavailable > 0 {
            Note::Incomplete {
                count: unavailable,
                // The others were read, and are encrypted or damaged.
                fetch: unresolved > 0,
            }
        } else if present.get() {
            Note::Scope
        } else {
            Note::Quiet
        }
    });
    styled::page()
        .test_id("attachment-center")
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .child(styled::toolbar(
            filters,
            (count, loading),
            act,
            search,
            cursor,
            controls,
            (advanced_open, choosing, presets_open),
        ))
        .child(styled::advanced(
            filters,
            act,
            advanced_open,
            presets_open,
            move || question.with(|q| q.as_ref().err().copied()),
        ))
        .child(if picker {
            extensions::picker_toolbar()
        } else {
            extensions::attachment_toolbar(
                account,
                move || question.with(|q| q.as_ref().ok().map(|(_, filter)| filter.clone())),
                status.selected,
                controls.selected_bytes,
                // Refresh must be available after an initial load failure,
                // even though there are no selectable results yet.
                computed(move || {
                    working.get() || operating.get() || center.pending.get().is_some()
                }),
                move || act(Action::Refresh),
            )
        })
        .child(ui::busy_edge(
            move || loading.get(),
            tr("attachments.scanning"),
        ))
        .child(when(
            move || picker || present.get() || status.batch.with(Option::is_some),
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
                        pointer,
                        preview,
                        move |id, part| {
                            actions.busy(id, part)
                                || center.retention.busy()
                                || center.opening.holds(id)
                        },
                        act,
                    )
                },
            )
            .otherwise(move || {
                styled::subdued(stale).child(dynamic(move || blank(nothing.get(), act)))
            }),
        )
        .child(center.retention.line(cursor, display))
        .child(center.retry_bar(status))
        .child(
            styled::footer(
                note,
                more,
                loading_more,
                move || results.loading() || stale.get() || results.with_error(|e| e.is_some()),
                look,
                cursor,
                act,
            )
            .when(picker && is_desktop(), |v| v.px_5()),
        )
        .child(when(
            move || presets_open.get(),
            move || presets::dialog(center, presets_open),
        ))
        .child(when(
            move || center.comparing.get(),
            move || compare::dialog(center),
        ))
        .child(when(
            move || center.versions.get(),
            move || versions::dialog(center),
        ))
        .child(when(
            move || center.finding.get(),
            move || find::dialog(center, picker),
        ))
        .child(center.transfer.modal())
        .child(center.retention.modal())
        // Preview always offers the original siblings, but never offer a
        // whole-message export while a filter hides some of those files.
        .child(actions.modal(move |id, total| {
            display.with_untracked(|d| {
                d.group(id)
                    .is_some_and(|group| group.targets(d.choices.expanded(id)).count() == total)
            })
        }))
}
